use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use libspa::pod::Pod;
use libspa::utils::Direction;
use pipeflow_core::{MeterReading, NodeId, NodeKind, ObjectSerial};
use pipewire::core::CoreRc;
use pipewire::properties::PropertiesBox;
use pipewire::stream::{StreamFlags, StreamListener, StreamRc};
use tracing::debug;

use crate::pod::build_monitor_format_pod;

/// Maximum age (in monotonic milliseconds) before a silent/paused meter slot decays to zero.
const METER_STALE_MS: u64 = 250;

/// Process-wide monotonic clock epoch initialized before entering PipeWire's RT thread.
static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

/// Initialize the monotonic clock epoch on a non-RT thread so PipeWire RT callbacks
/// only ever perform a lock-free `OnceLock::get()` load.
fn ensure_monotonic_epoch() -> &'static Instant {
    MONOTONIC_EPOCH.get_or_init(Instant::now)
}

/// Return elapsed milliseconds since the monotonic epoch, shifted by `+1` so `0`
/// stays reserved as the "never written" sentinel.
///
/// Real-time safe once `ensure_monotonic_epoch()` has run (guaranteed by
/// `AtomicMeterSlot::new`, `AtomicMeterSlot::default`, and `MeterManager::new`):
/// zero locks, zero heap allocations, and immune to wall-clock jumps.
#[inline]
fn monotonic_ms() -> u64 {
    let Some(epoch) = MONOTONIC_EPOCH.get() else {
        return 1;
    };
    let elapsed = epoch.elapsed().as_millis();
    u64::try_from(elapsed).unwrap_or(u64::MAX).saturating_add(1)
}

/// Safely slice a PipeWire audio buffer chunk without unchecked addition or panics.
#[inline]
fn extract_audio_chunk(raw_bytes: &[u8], offset: usize, size: usize) -> Option<&[u8]> {
    if size < 4 {
        return None;
    }
    let end = offset.checked_add(size)?;
    raw_bytes.get(offset..end)
}

/// Lock-free, real-time safe storage for stereo peak & RMS meter levels.
/// Written from PipeWire's RT audio callback thread and read from the GUI thread.
#[derive(Debug)]
pub struct AtomicMeterSlot {
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    rms_l: AtomicU32,
    rms_r: AtomicU32,
    last_update_ms: AtomicU64,
}

impl Default for AtomicMeterSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicMeterSlot {
    pub fn new() -> Self {
        let _ = ensure_monotonic_epoch();
        Self {
            peak_l: AtomicU32::new(0),
            peak_r: AtomicU32::new(0),
            rms_l: AtomicU32::new(0),
            rms_r: AtomicU32::new(0),
            last_update_ms: AtomicU64::new(0),
        }
    }

    pub fn store(&self, peak_l: f32, peak_r: f32, rms_l: f32, rms_r: f32) {
        self.store_at(peak_l, peak_r, rms_l, rms_r, monotonic_ms());
    }

    pub fn load(&self) -> MeterReading {
        self.load_at(monotonic_ms())
    }

    fn store_at(&self, peak_l: f32, peak_r: f32, rms_l: f32, rms_r: f32, now_ms: u64) {
        self.peak_l.store(peak_l.to_bits(), Ordering::Relaxed);
        self.peak_r.store(peak_r.to_bits(), Ordering::Relaxed);
        self.rms_l.store(rms_l.to_bits(), Ordering::Relaxed);
        self.rms_r.store(rms_r.to_bits(), Ordering::Relaxed);
        self.last_update_ms.store(now_ms, Ordering::Release);
    }

    fn load_at(&self, now_ms: u64) -> MeterReading {
        // If no buffers arrived recently (stream paused/suspended), decay cleanly to silence.
        let last = self.last_update_ms.load(Ordering::Acquire);
        if last == 0 || now_ms.saturating_sub(last) > METER_STALE_MS {
            return MeterReading::default();
        }
        MeterReading {
            peak_l: f32::from_bits(self.peak_l.load(Ordering::Relaxed)),
            peak_r: f32::from_bits(self.peak_r.load(Ordering::Relaxed)),
            rms_l: f32::from_bits(self.rms_l.load(Ordering::Relaxed)),
            rms_r: f32::from_bits(self.rms_r.load(Ordering::Relaxed)),
        }
    }
}

pub struct MeterTarget {
    pub node_id: NodeId,
    pub serial: ObjectSerial,
    pub kind: NodeKind,
}

struct ActiveMonitor {
    _stream: StreamRc,
    _listener: StreamListener<MeterCallbackState>,
}

struct MeterCallbackState {
    slot: Arc<AtomicMeterSlot>,
    channels: usize,
}

/// Manages passive PipeWire capture streams for live audio level meters.
/// Lives exclusively on the PipeWire mainloop thread.
pub struct MeterManager {
    core: CoreRc,
    active: HashMap<NodeId, ActiveMonitor>,
    slots: Arc<std::sync::RwLock<BTreeMap<NodeId, Arc<AtomicMeterSlot>>>>,
}

impl MeterManager {
    pub fn new(
        core: CoreRc,
        slots: Arc<std::sync::RwLock<BTreeMap<NodeId, Arc<AtomicMeterSlot>>>>,
    ) -> Self {
        let _ = ensure_monotonic_epoch();
        Self {
            core,
            active: HashMap::new(),
            slots,
        }
    }

    /// Reconcile active passive monitor streams to match `targets`.
    pub fn set_targets(&mut self, targets: &[MeterTarget]) {
        let desired: HashSet<NodeId> = targets.iter().map(|t| t.node_id).collect();

        // Tear down streams no longer requested.
        let stale: Vec<NodeId> = self
            .active
            .keys()
            .copied()
            .filter(|id| !desired.contains(id))
            .collect();
        for id in stale {
            self.active.remove(&id);
            if let Ok(mut map) = self.slots.write() {
                map.remove(&id);
            }
        }

        // Attach passive monitor streams for newly requested targets.
        for target in targets {
            if self.active.contains_key(&target.node_id) {
                continue;
            }
            if let Some((monitor, slot)) = self.spawn_monitor(target) {
                self.active.insert(target.node_id, monitor);
                if let Ok(mut map) = self.slots.write() {
                    map.insert(target.node_id, slot);
                }
            }
        }
    }

    pub fn remove_node(&mut self, node_id: NodeId) {
        self.active.remove(&node_id);
        if let Ok(mut map) = self.slots.write() {
            map.remove(&node_id);
        }
    }

    pub fn clear(&mut self) {
        self.active.clear();
        if let Ok(mut map) = self.slots.write() {
            map.clear();
        }
    }

    fn spawn_monitor(&self, target: &MeterTarget) -> Option<(ActiveMonitor, Arc<AtomicMeterSlot>)> {
        let mut props = PropertiesBox::new();
        props.insert("media.type", "Audio");
        props.insert("media.category", "Capture");
        props.insert("media.role", "Monitor");
        props.insert("node.name", format!("pipeflow.meter.{}", target.node_id));
        props.insert("node.description", "PipeFlow Level Meter");
        props.insert("application.name", "PipeFlow");
        // Passive mode prevents waking suspended audio hardware solely for UI metering.
        props.insert("node.passive", "true");
        props.insert("node.dont-reconnect", "true");
        props.insert("stream.monitor", "true");
        props.insert("target.object", target.serial.to_string());
        if target.kind.is_sink_like() {
            props.insert("stream.capture.sink", "true");
        }

        let stream = StreamRc::new(
            self.core.clone(),
            &format!("pipeflow-meter-{}", target.node_id),
            props,
        )
        .ok()?;

        let slot = Arc::new(AtomicMeterSlot::default());
        let cb_state = MeterCallbackState {
            slot: Arc::clone(&slot),
            channels: 2,
        };

        let listener = stream
            .add_local_listener_with_user_data(cb_state)
            .process(|stream, state| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let datas = buffer.datas_mut();
                let Some(data) = datas.first_mut() else {
                    return;
                };
                let (size, offset) = {
                    let chunk = data.chunk();
                    (chunk.size() as usize, chunk.offset() as usize)
                };
                let Some(raw_bytes) = data.data() else {
                    return;
                };
                let Some(slice) = extract_audio_chunk(raw_bytes, offset, size) else {
                    return;
                };
                let sample_count = slice.len() / 4;
                if sample_count == 0 {
                    return;
                }

                let mut peak_l = 0.0_f32;
                let mut peak_r = 0.0_f32;
                let mut sum_sq_l = 0.0_f32;
                let mut sum_sq_r = 0.0_f32;
                let mut frames = 0usize;

                let channels = state.channels.max(1);
                for (idx, bytes) in slice.as_chunks::<4>().0.iter().enumerate() {
                    let sample = f32::from_le_bytes(*bytes);
                    let abs = if sample.is_finite() {
                        sample.abs()
                    } else {
                        0.0
                    };
                    let ch = idx % channels;
                    if ch == 0 {
                        peak_l = peak_l.max(abs);
                        sum_sq_l += abs * abs;
                        frames += 1;
                    } else if ch == 1 {
                        peak_r = peak_r.max(abs);
                        sum_sq_r += abs * abs;
                    }
                }

                if channels == 1 {
                    peak_r = peak_l;
                    sum_sq_r = sum_sq_l;
                }
                let inv = 1.0 / (frames.max(1) as f32);
                let rms_l = (sum_sq_l * inv).sqrt().clamp(0.0, 1.0);
                let rms_r = (sum_sq_r * inv).sqrt().clamp(0.0, 1.0);
                state
                    .slot
                    .store(peak_l.clamp(0.0, 1.0), peak_r.clamp(0.0, 1.0), rms_l, rms_r);
            })
            .register()
            .ok()?;

        let format_bytes = build_monitor_format_pod(2, 48_000).ok()?;
        let format_pod = Pod::from_bytes(&format_bytes)?;
        let mut params = [format_pod];

        if let Err(err) = stream.connect(
            Direction::Input,
            None,
            StreamFlags::AUTOCONNECT
                | StreamFlags::MAP_BUFFERS
                | StreamFlags::RT_PROCESS
                | StreamFlags::DONT_RECONNECT,
            &mut params,
        ) {
            debug!(
                "failed to connect monitor stream for node {}: {err}",
                target.node_id
            );
            return None;
        }

        Some((
            ActiveMonitor {
                _stream: stream,
                _listener: listener,
            },
            slot,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_meter_slot_uses_monotonic_clock_and_reads_immediately() {
        let slot = AtomicMeterSlot::default();
        assert!(MONOTONIC_EPOCH.get().is_some());
        assert_eq!(slot.load(), MeterReading::default());

        let t1 = monotonic_ms();
        assert!(t1 >= 1);

        slot.store(0.8, 0.6, 0.4, 0.3);
        let reading = slot.load();
        assert!((reading.peak_l - 0.8).abs() < 1e-6);
        assert!((reading.peak_r - 0.6).abs() < 1e-6);
        assert!((reading.rms_l - 0.4).abs() < 1e-6);
        assert!((reading.rms_r - 0.3).abs() < 1e-6);

        let t2 = monotonic_ms();
        assert!(t2 >= t1);
    }

    #[test]
    fn atomic_meter_slot_decays_after_staleness_window() {
        let slot = AtomicMeterSlot::new();
        slot.store_at(0.75, 0.5, 0.3, 0.2, 100);

        // Fresh at exact write timestamp and right at the staleness boundary.
        let at_write = slot.load_at(100);
        assert!((at_write.peak_l - 0.75).abs() < 1e-6);
        let at_boundary = slot.load_at(100 + METER_STALE_MS);
        assert!((at_boundary.peak_r - 0.5).abs() < 1e-6);

        // Reader timestamp slightly behind concurrent writer does not underflow.
        let concurrent = slot.load_at(99);
        assert!((concurrent.rms_l - 0.3).abs() < 1e-6);

        // Past the staleness threshold, decays cleanly to silence.
        assert_eq!(
            slot.load_at(100 + METER_STALE_MS + 1),
            MeterReading::default()
        );
    }

    #[test]
    fn extract_audio_chunk_handles_overflow_and_bounds() {
        let buf = [0u8; 16];

        // Overflowing offset + size must return None without panic or wraparound.
        assert!(extract_audio_chunk(&buf, usize::MAX, 4).is_none());
        assert!(extract_audio_chunk(&buf, usize::MAX - 2, 4).is_none());
        assert!(extract_audio_chunk(&buf, 4, usize::MAX).is_none());

        // Under-minimum chunk size and out-of-bounds ranges return None.
        assert!(extract_audio_chunk(&buf, 0, 0).is_none());
        assert!(extract_audio_chunk(&buf, 0, 3).is_none());
        assert!(extract_audio_chunk(&buf, 12, 8).is_none());
        assert!(extract_audio_chunk(&buf, 20, 4).is_none());

        // Valid range slices cleanly.
        let slice = extract_audio_chunk(&buf, 4, 8).unwrap();
        assert_eq!(slice.len(), 8);
    }
}
