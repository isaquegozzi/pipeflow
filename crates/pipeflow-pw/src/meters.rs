use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use libspa::pod::Pod;
use libspa::utils::Direction;
use pipeflow_core::{MeterReading, NodeId, NodeKind, ObjectSerial};
use pipewire::core::CoreRc;
use pipewire::properties::PropertiesBox;
use pipewire::stream::{StreamFlags, StreamListener, StreamRc};
use tracing::debug;

use crate::pod::build_monitor_format_pod;

/// Lock-free, real-time safe storage for stereo peak & RMS meter levels.
/// Written from PipeWire's RT audio callback thread and read from the GUI thread.
#[derive(Debug, Default)]
pub struct AtomicMeterSlot {
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    rms_l: AtomicU32,
    rms_r: AtomicU32,
    last_update_ms: AtomicU64,
}

impl AtomicMeterSlot {
    pub fn store(&self, peak_l: f32, peak_r: f32, rms_l: f32, rms_r: f32) {
        self.peak_l.store(peak_l.to_bits(), Ordering::Relaxed);
        self.peak_r.store(peak_r.to_bits(), Ordering::Relaxed);
        self.rms_l.store(rms_l.to_bits(), Ordering::Relaxed);
        self.rms_r.store(rms_r.to_bits(), Ordering::Relaxed);
        self.last_update_ms.store(now_ms(), Ordering::Relaxed);
    }

    pub fn load(&self) -> MeterReading {
        // If no buffers arrived recently (stream paused/suspended), decay cleanly to silence.
        let last = self.last_update_ms.load(Ordering::Relaxed);
        if last == 0 || now_ms().saturating_sub(last) > 250 {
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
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
                if size < 4 || offset + size > raw_bytes.len() {
                    return;
                }
                let slice = &raw_bytes[offset..offset + size];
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
