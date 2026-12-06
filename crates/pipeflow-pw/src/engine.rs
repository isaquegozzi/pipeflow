use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded};
use libspa::param::ParamType;
use libspa::pod::Pod;
use pipeflow_core::{
    AudioBackend, AudioGraph, AudioLink, AudioNode, AudioPort, CoreError, CoreResult, GraphAction,
    LinkId, MeterReading, NodeId, NodeKind, NodeState, PortId, cubic_to_linear,
};
use pipewire::channel as pw_channel;
use pipewire::context::ContextRc;
use pipewire::core::CoreRc;
use pipewire::link::Link;
use pipewire::main_loop::MainLoopRc;
use pipewire::metadata::{Metadata, MetadataListener};
use pipewire::node::{Node, NodeListener, NodeState as PwNodeState};
use pipewire::properties::PropertiesBox;
use pipewire::registry::RegistryRc;
use pipewire::types::ObjectType;
use serde_json::json;
use tracing::{debug, trace, warn};

use crate::meters::{AtomicMeterSlot, MeterManager, MeterTarget};
use crate::pod::{build_channel_volumes_pod, build_mute_pod, parse_node_props};

/// Events emitted by the live PipeWire thread so GUI & daemon can react without polling.
#[derive(Debug, Clone)]
pub enum PwEvent {
    GraphChanged,
    StreamAdded(NodeId),
    DefaultSinkChanged(String),
}

enum EngineCmd {
    ApplyAction {
        action: GraphAction,
        reply: Sender<CoreResult<()>>,
    },
    Sync {
        reply: Sender<CoreResult<()>>,
    },
    SetMeterTargets(Vec<NodeId>),
    ClearMeters,
    Shutdown,
}

/// Live native PipeWire audio backend owning a dedicated `pw_main_loop` thread.
pub struct PipeWireBackend {
    cmd_tx: pw_channel::Sender<EngineCmd>,
    graph: Arc<RwLock<AudioGraph>>,
    meter_slots: Arc<RwLock<BTreeMap<NodeId, Arc<AtomicMeterSlot>>>>,
    events_rx: Receiver<PwEvent>,
    thread: Option<JoinHandle<()>>,
}

impl PipeWireBackend {
    /// Connect to the running PipeWire daemon and wait for the initial double-sync
    /// graph snapshot (all devices, streams, volumes, links, and metadata populated).
    pub fn connect() -> CoreResult<Self> {
        let graph = Arc::new(RwLock::new(AudioGraph::default()));
        let meter_slots = Arc::new(RwLock::new(BTreeMap::new()));
        let (pw_tx, pw_rx) = pw_channel::channel::<EngineCmd>();
        let (ready_tx, ready_rx) = bounded::<CoreResult<()>>(1);
        let (events_tx, events_rx) = bounded::<PwEvent>(256);

        let graph_thread = Arc::clone(&graph);
        let meter_slots_thread = Arc::clone(&meter_slots);

        let thread = thread::Builder::new()
            .name("pipeflow-pw".to_string())
            .spawn(move || {
                run_pw_thread(pw_rx, ready_tx, events_tx, graph_thread, meter_slots_thread);
            })
            .map_err(|e| CoreError::Backend(format!("failed to spawn PipeWire thread: {e}")))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                cmd_tx: pw_tx,
                graph,
                meter_slots,
                events_rx,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => Err(CoreError::Backend(
                "timed out waiting for initial PipeWire graph sync".to_string(),
            )),
        }
    }

    /// Perform an explicit server roundtrip (`core.sync`) so all queued mutations
    /// have been processed and reflected back in `snapshot()`.
    pub fn sync(&self) -> CoreResult<()> {
        let (tx, rx) = bounded(1);
        self.cmd_tx
            .send(EngineCmd::Sync { reply: tx })
            .map_err(|_| CoreError::Backend("PipeWire thread is not running".to_string()))?;
        rx.recv_timeout(Duration::from_secs(3))
            .map_err(|_| CoreError::Backend("timed out waiting for PipeWire sync".to_string()))?
    }

    /// Receive reactive graph change notifications (non-blocking drain or blocking wait).
    pub fn events(&self) -> &Receiver<PwEvent> {
        &self.events_rx
    }

    /// Start/update passive audio level monitor streams for the given visible node IDs.
    pub fn set_meter_targets(&self, node_ids: Vec<NodeId>) {
        let _ = self.cmd_tx.send(EngineCmd::SetMeterTargets(node_ids));
    }

    /// Stop all passive monitor streams (e.g. when hiding window or exiting).
    pub fn clear_meters(&self) {
        let _ = self.cmd_tx.send(EngineCmd::ClearMeters);
    }
}

impl Drop for PipeWireBackend {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(EngineCmd::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl AudioBackend for PipeWireBackend {
    fn snapshot(&self) -> CoreResult<AudioGraph> {
        self.graph
            .read()
            .map(|g| g.clone())
            .map_err(|_| CoreError::Backend("graph lock poisoned".to_string()))
    }

    fn apply_action(&mut self, action: &GraphAction) -> CoreResult<()> {
        let (tx, rx) = bounded(1);
        self.cmd_tx
            .send(EngineCmd::ApplyAction {
                action: action.clone(),
                reply: tx,
            })
            .map_err(|_| CoreError::Backend("PipeWire thread is not running".to_string()))?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| CoreError::Backend("timed out applying PipeWire action".to_string()))?
    }

    fn meters(&self) -> BTreeMap<NodeId, MeterReading> {
        let Ok(slots) = self.meter_slots.read() else {
            return BTreeMap::new();
        };
        slots.iter().map(|(&id, slot)| (id, slot.load())).collect()
    }
}

struct BoundNode {
    proxy: Node,
    _listener: NodeListener,
}

struct BoundMetadata {
    proxy: Metadata,
    _listener: MetadataListener,
}

enum PendingSyncKind {
    InitialBurst,
    InitialParams(Sender<CoreResult<()>>),
    Caller(Sender<CoreResult<()>>),
}

struct PendingBusLink {
    bus_node_name: String,
    target_sink_name: String,
    volume_cubic: Option<f32>,
    reply: Option<Sender<CoreResult<()>>>,
}

struct PwThreadState {
    core: CoreRc,
    registry: RegistryRc,
    graph: Arc<RwLock<AudioGraph>>,
    events_tx: Sender<PwEvent>,
    bound_nodes: HashMap<NodeId, BoundNode>,
    default_metadata: Option<BoundMetadata>,
    settings_metadata: Option<BoundMetadata>,
    meter_manager: MeterManager,
    pending_syncs: HashMap<i32, PendingSyncKind>,
    pending_bus_links: Vec<PendingBusLink>,
    initial_ready: bool,
}

impl PwThreadState {
    fn notify(&self, event: PwEvent) {
        let _ = self.events_tx.try_send(event);
    }

    fn schedule_sync(&mut self, kind: PendingSyncKind) -> CoreResult<()> {
        let seq = self
            .core
            .sync(0)
            .map_err(|e| CoreError::Backend(format!("pw_core_sync failed: {e}")))?;
        self.pending_syncs.insert(seq.seq(), kind);
        Ok(())
    }

    fn apply_action(&mut self, action: GraphAction, reply: Sender<CoreResult<()>>) {
        match action {
            GraphAction::SetDefaultSink { node_name } => {
                let res =
                    self.set_default_metadata_json("default.configured.audio.sink", &node_name);
                if res.is_ok() {
                    if let Ok(mut g) = self.graph.write() {
                        g.default_sink_name = Some(node_name.clone());
                    }
                    self.notify(PwEvent::DefaultSinkChanged(node_name));
                    let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
                } else {
                    let _ = reply.send(res);
                }
            }
            GraphAction::SetDefaultSource { node_name } => {
                let res =
                    self.set_default_metadata_json("default.configured.audio.source", &node_name);
                if res.is_ok() {
                    if let Ok(mut g) = self.graph.write() {
                        g.default_source_name = Some(node_name);
                    }
                    self.notify(PwEvent::GraphChanged);
                    let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
                } else {
                    let _ = reply.send(res);
                }
            }
            GraphAction::SetNodeVolume {
                node_id,
                volume_cubic,
                ..
            } => {
                let res = self.set_node_volume(node_id, volume_cubic);
                let _ = reply.send(res);
            }
            GraphAction::SetNodeMute { node_id, muted, .. } => {
                let res = self.set_node_mute(node_id, muted);
                let _ = reply.send(res);
            }
            GraphAction::RouteStream {
                stream_id,
                target_sink_name,
                target_sink_serial,
                ..
            } => {
                let res = self.route_stream(stream_id, &target_sink_name, target_sink_serial);
                if res.is_ok() {
                    let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
                } else {
                    let _ = reply.send(res);
                }
            }
            GraphAction::EnsureVirtualBus {
                name,
                description,
                target_sink_name,
                volume_cubic,
            } => {
                let full_name = AudioNode::node_name_for_bus(&name);
                let existing_id = self
                    .graph
                    .read()
                    .ok()
                    .and_then(|g| g.node_by_name(&full_name).map(|n| n.id));

                if let Some(bus_id) = existing_id {
                    let mut res = self.connect_virtual_bus(&full_name, &target_sink_name);
                    if res.is_ok()
                        && let Some(vol) = volume_cubic
                    {
                        res = self.set_node_volume(bus_id, vol);
                    }
                    if res.is_ok() {
                        let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
                    } else {
                        let _ = reply.send(res);
                    }
                    return;
                }

                let mut props = PropertiesBox::new();
                props.insert("factory.name", "support.null-audio-sink");
                props.insert("node.name", full_name.clone());
                props.insert("node.description", description);
                props.insert("media.class", "Audio/Sink");
                props.insert("audio.position", "FL,FR");
                props.insert("monitor.channel-volumes", "true");
                props.insert("monitor.passthrough", "true");
                props.insert("object.linger", "true");
                props.insert("pipeflow.bus", name);

                match self.core.create_object::<Node>("adapter", &props) {
                    Ok(_lingering_proxy) => {
                        // WirePlumber instantiates the null-sink's monitor_FL/FR ports
                        // asynchronously after node creation. Queue linking and initial volume
                        // reactively as soon as the bus's output ports appear in the registry.
                        self.pending_bus_links.push(PendingBusLink {
                            bus_node_name: full_name,
                            target_sink_name,
                            volume_cubic,
                            reply: Some(reply),
                        });
                    }
                    Err(e) => {
                        let _ = reply.send(Err(CoreError::Backend(format!(
                            "failed to create virtual bus node: {e}"
                        ))));
                    }
                }
            }
            GraphAction::ConnectVirtualBus {
                bus_node_name,
                target_sink_name,
            } => {
                let res = self.connect_virtual_bus(&bus_node_name, &target_sink_name);
                if res.is_ok() {
                    let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
                } else {
                    let _ = reply.send(res);
                }
            }
            GraphAction::RemoveVirtualBus { node_id, .. } => {
                let link_ids: Vec<LinkId> = self
                    .graph
                    .read()
                    .map(|g| {
                        g.links
                            .values()
                            .filter(|l| l.output_node_id == node_id || l.input_node_id == node_id)
                            .map(|l| l.id)
                            .collect()
                    })
                    .unwrap_or_default();
                for lid in link_ids {
                    let _ = self.registry.destroy_global(lid);
                }
                let _ = self.registry.destroy_global(node_id);
                let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
            }
            GraphAction::SetClockQuantum { quantum } => {
                let res = self.set_settings_metadata("clock.force-quantum", &quantum.to_string());
                if res.is_ok() {
                    if let Ok(mut g) = self.graph.write() {
                        g.clock.force_quantum = quantum;
                    }
                    self.notify(PwEvent::GraphChanged);
                    let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
                } else {
                    let _ = reply.send(res);
                }
            }
            GraphAction::SetClockRate { rate } => {
                let res = self.set_settings_metadata("clock.force-rate", &rate.to_string());
                if res.is_ok() {
                    if let Ok(mut g) = self.graph.write() {
                        g.clock.force_rate = rate;
                    }
                    self.notify(PwEvent::GraphChanged);
                    let _ = self.schedule_sync(PendingSyncKind::Caller(reply));
                } else {
                    let _ = reply.send(res);
                }
            }
        }
    }

    fn set_default_metadata_json(&self, key: &str, node_name: &str) -> CoreResult<()> {
        let meta = self.default_metadata.as_ref().ok_or_else(|| {
            CoreError::Backend("WirePlumber 'default' metadata not available".into())
        })?;
        let payload = json!({ "name": node_name }).to_string();
        meta.proxy
            .set_property(0, key, Some("Spa:String:JSON"), Some(&payload));
        Ok(())
    }

    fn set_settings_metadata(&self, key: &str, value: &str) -> CoreResult<()> {
        let meta = self.settings_metadata.as_ref().ok_or_else(|| {
            CoreError::Backend("PipeWire 'settings' metadata not available".into())
        })?;
        meta.proxy.set_property(0, key, None, Some(value));
        Ok(())
    }

    fn set_node_volume(&self, node_id: NodeId, volume_cubic: f32) -> CoreResult<()> {
        let bound = self
            .bound_nodes
            .get(&node_id)
            .ok_or_else(|| CoreError::NodeNotFound(node_id.to_string()))?;
        let channels = self
            .graph
            .read()
            .ok()
            .and_then(|g| g.nodes.get(&node_id).map(|n| n.channels.max(1)))
            .unwrap_or(2);
        let linear = cubic_to_linear(volume_cubic);
        let volumes = vec![linear; channels];
        let pod_bytes = build_channel_volumes_pod(&volumes).map_err(CoreError::Backend)?;
        let pod = Pod::from_bytes(&pod_bytes)
            .ok_or_else(|| CoreError::Backend("invalid volume SPA POD".into()))?;
        bound.proxy.set_param(ParamType::Props, 0, pod);

        // Optimistic update so slider feels instantaneous while PipeWire confirms.
        if let Ok(mut g) = self.graph.write()
            && let Some(node) = g.nodes.get_mut(&node_id)
        {
            node.set_linear_volumes(volumes);
        }
        self.notify(PwEvent::GraphChanged);
        Ok(())
    }

    fn set_node_mute(&self, node_id: NodeId, muted: bool) -> CoreResult<()> {
        let bound = self
            .bound_nodes
            .get(&node_id)
            .ok_or_else(|| CoreError::NodeNotFound(node_id.to_string()))?;
        let pod_bytes = build_mute_pod(muted).map_err(CoreError::Backend)?;
        let pod = Pod::from_bytes(&pod_bytes)
            .ok_or_else(|| CoreError::Backend("invalid mute SPA POD".into()))?;
        bound.proxy.set_param(ParamType::Props, 0, pod);

        if let Ok(mut g) = self.graph.write()
            && let Some(node) = g.nodes.get_mut(&node_id)
        {
            node.muted = muted;
        }
        self.notify(PwEvent::GraphChanged);
        Ok(())
    }

    fn route_stream(
        &self,
        stream_id: NodeId,
        target_sink_name: &str,
        target_sink_serial: Option<u64>,
    ) -> CoreResult<()> {
        let meta = self.default_metadata.as_ref().ok_or_else(|| {
            CoreError::Backend("WirePlumber 'default' metadata not available".into())
        })?;

        // Resolve serial from live graph if not supplied (e.g. bus just created in same plan).
        let resolved_serial = target_sink_serial.or_else(|| {
            self.graph
                .read()
                .ok()
                .and_then(|g| g.node_by_name(target_sink_name).map(|n| n.serial))
        });

        let target_value = resolved_serial
            .map(|s| s.to_string())
            .unwrap_or_else(|| target_sink_name.to_string());

        // WirePlumber 0.5 watches `target.object` on `default` metadata to move streams cleanly.
        meta.proxy
            .set_property(stream_id, "target.object", None, Some(&target_value));
        meta.proxy
            .set_property(stream_id, "target.node", None, None);

        if let Ok(mut g) = self.graph.write()
            && let Some(stream) = g.nodes.get_mut(&stream_id)
        {
            stream.target_object = Some(target_value);
        }
        self.notify(PwEvent::GraphChanged);
        Ok(())
    }

    /// Check if any newly created virtual bus now has its stereo monitor output ports ready
    /// and complete its lingering links to its target physical sink.
    fn try_complete_pending_bus_links(&mut self) {
        if self.pending_bus_links.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        let pending = std::mem::take(&mut self.pending_bus_links);
        for mut item in pending {
            let bus_ready = self.graph.read().ok().and_then(|g| {
                let bus = g.node_by_name(&item.bus_node_name)?;
                let count = g
                    .ports
                    .values()
                    .filter(|p| p.node_id == bus.id && !p.is_input)
                    .count();
                (count >= 2).then_some(bus.id)
            });

            if let Some(bus_id) = bus_ready {
                let mut res = self.connect_virtual_bus(&item.bus_node_name, &item.target_sink_name);
                if res.is_ok()
                    && let Some(vol) = item.volume_cubic
                {
                    res = self.set_node_volume(bus_id, vol);
                }
                if let Some(reply) = item.reply.take() {
                    if res.is_ok() {
                        if self.schedule_sync(PendingSyncKind::Caller(reply)).is_err() {
                            warn!(
                                "failed to sync after linking virtual bus {}",
                                item.bus_node_name
                            );
                        }
                    } else {
                        let _ = reply.send(res);
                    }
                }
            } else {
                remaining.push(item);
            }
        }
        self.pending_bus_links = remaining;
    }

    fn connect_virtual_bus(&self, bus_node_name: &str, target_sink_name: &str) -> CoreResult<()> {
        let (bus_id, bus_out_ports, target_id, target_in_ports, old_links) = {
            let g = self
                .graph
                .read()
                .map_err(|_| CoreError::Backend("graph lock poisoned".into()))?;
            let bus = g
                .node_by_name(bus_node_name)
                .ok_or_else(|| CoreError::NodeNotFound(bus_node_name.to_string()))?;
            let target = g
                .node_by_name(target_sink_name)
                .ok_or_else(|| CoreError::NodeNotFound(target_sink_name.to_string()))?;

            let bus_out: Vec<AudioPort> = g
                .ports
                .values()
                .filter(|p| p.node_id == bus.id && !p.is_input)
                .cloned()
                .collect();
            let target_in: Vec<AudioPort> = g
                .ports
                .values()
                .filter(|p| p.node_id == target.id && p.is_input)
                .cloned()
                .collect();
            let old_links: Vec<LinkId> = g
                .links
                .values()
                .filter(|l| l.output_node_id == bus.id)
                .map(|l| l.id)
                .collect();
            (bus.id, bus_out, target.id, target_in, old_links)
        };

        for link_id in old_links {
            let _ = self.registry.destroy_global(link_id);
        }

        // Pair monitor_FL -> playback_FL, monitor_FR -> playback_FR (fallback by index).
        for (idx, out_port) in bus_out_ports.iter().enumerate() {
            let matched_in = target_in_ports
                .iter()
                .find(|inp| !out_port.channel.is_empty() && inp.channel == out_port.channel)
                .or_else(|| target_in_ports.get(idx));
            let Some(in_port) = matched_in else {
                continue;
            };

            let mut props = PropertiesBox::new();
            props.insert("link.output.node", bus_id.to_string());
            props.insert("link.output.port", out_port.id.to_string());
            props.insert("link.input.node", target_id.to_string());
            props.insert("link.input.port", in_port.id.to_string());
            props.insert("object.linger", "true");

            if let Err(err) = self.core.create_object::<Link>("link-factory", &props) {
                warn!(
                    "failed to link virtual bus port {} -> {}: {err}",
                    out_port.name, in_port.name
                );
            }
        }
        Ok(())
    }
}

fn run_pw_thread(
    cmd_rx: pw_channel::Receiver<EngineCmd>,
    ready_tx: Sender<CoreResult<()>>,
    events_tx: Sender<PwEvent>,
    graph: Arc<RwLock<AudioGraph>>,
    meter_slots: Arc<RwLock<BTreeMap<NodeId, Arc<AtomicMeterSlot>>>>,
) {
    pipewire::init();

    let mainloop = match MainLoopRc::new(None) {
        Ok(ml) => ml,
        Err(e) => {
            let _ = ready_tx.send(Err(CoreError::Backend(format!(
                "failed to create PipeWire MainLoop: {e}"
            ))));
            return;
        }
    };
    let context = match ContextRc::new(&mainloop, None) {
        Ok(ctx) => ctx,
        Err(e) => {
            let _ = ready_tx.send(Err(CoreError::Backend(format!(
                "failed to create PipeWire Context: {e}"
            ))));
            return;
        }
    };
    let core = match context.connect_rc(None) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready_tx.send(Err(CoreError::Backend(format!(
                "failed to connect to PipeWire daemon (is pipewire running?): {e}"
            ))));
            return;
        }
    };
    let registry = match core.get_registry_rc() {
        Ok(r) => r,
        Err(e) => {
            let _ = ready_tx.send(Err(CoreError::Backend(format!(
                "failed to acquire PipeWire registry: {e}"
            ))));
            return;
        }
    };

    let meter_manager = MeterManager::new(core.clone(), meter_slots);
    let state = Rc::new(RefCell::new(PwThreadState {
        core: core.clone(),
        registry: registry.clone(),
        graph,
        events_tx,
        bound_nodes: HashMap::new(),
        default_metadata: None,
        settings_metadata: None,
        meter_manager,
        pending_syncs: HashMap::new(),
        pending_bus_links: Vec::new(),
        initial_ready: false,
    }));

    // Handle core `done` events (double-sync startup + action barriers)
    let ready_tx_cell = Rc::new(RefCell::new(Some(ready_tx)));
    let _core_listener = core
        .add_listener_local()
        .done({
            let state = Rc::clone(&state);
            let ready_tx_cell = Rc::clone(&ready_tx_cell);
            move |_id, seq| {
                let kind = state.borrow_mut().pending_syncs.remove(&seq.seq());
                let Some(kind) = kind else {
                    return;
                };
                match kind {
                    PendingSyncKind::InitialBurst => {
                        // First sync guaranteed all initial globals were bound; second sync
                        // guarantees all bound nodes' info/Props & metadata properties arrived.
                        if let Some(rtx) = ready_tx_cell.borrow_mut().take() {
                            let mut st = state.borrow_mut();
                            if let Err(err) = st.schedule_sync(PendingSyncKind::InitialParams(rtx))
                            {
                                warn!("second initial sync failed: {err}");
                            }
                        }
                    }
                    PendingSyncKind::InitialParams(rtx) => {
                        state.borrow_mut().initial_ready = true;
                        let _ = rtx.send(Ok(()));
                    }
                    PendingSyncKind::Caller(rtx) => {
                        let _ = rtx.send(Ok(()));
                    }
                }
            }
        })
        .error(|id, seq, res, message| {
            debug!("PipeWire core error on id={id} seq={seq} res={res}: {message}");
        })
        .register();

    // Registry global / global_remove listener
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let state = Rc::clone(&state);
            move |global| {
                let Some(props) = global.props else {
                    return;
                };
                match global.type_ {
                    ObjectType::Node => {
                        let Some(media_class) = props.get("media.class") else {
                            return;
                        };
                        let node_name = props.get("node.name").unwrap_or("").to_string();
                        // Skip PipeFlow's own passive level meter streams so they never clutter the mixer!
                        if node_name.starts_with("pipeflow.meter.") {
                            return;
                        }
                        let is_bus = props.get("pipeflow.bus").is_some()
                            || node_name.starts_with(pipeflow_core::VIRTUAL_BUS_PREFIX);
                        let Some(kind) = NodeKind::from_media_class(media_class, is_bus) else {
                            return;
                        };

                        let serial = props
                            .get("object.serial")
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(global.id as u64);
                        let description = props
                            .get("node.description")
                            .or_else(|| props.get("node.nick"))
                            .unwrap_or(&node_name)
                            .to_string();
                        let app_name = props.get("application.name").map(ToOwned::to_owned);
                        let app_icon = props.get("application.icon-name").map(ToOwned::to_owned);
                        let media_name = props.get("media.name").map(ToOwned::to_owned);
                        let device_id = props.get("device.id").and_then(|s| s.parse::<u32>().ok());
                        let bus_name = props
                            .get("pipeflow.bus")
                            .map(ToOwned::to_owned)
                            .or_else(|| AudioNode::bus_slug_from_node_name(&node_name));

                        let node_id = global.id;
                        let audio_node = AudioNode {
                            id: node_id,
                            serial,
                            kind,
                            state: NodeState::Idle,
                            name: node_name,
                            description,
                            app_name,
                            app_icon,
                            media_name,
                            device_id,
                            volume: 1.0,
                            channel_volumes_linear: vec![1.0, 1.0],
                            channels: 2,
                            muted: false,
                            is_pipeflow_bus: is_bus,
                            bus_name,
                            target_object: None,
                        };

                        let initial_ready = {
                            let st = state.borrow();
                            if let Ok(mut g) = st.graph.write() {
                                g.nodes.insert(node_id, audio_node);
                            }
                            st.initial_ready
                        };

                        // Bind proxy to listen for live state, props, volume, and mute updates
                        let proxy: Node = {
                            let st = state.borrow();
                            match st.registry.bind(global) {
                                Ok(n) => n,
                                Err(e) => {
                                    debug!("failed to bind Node {node_id}: {e}");
                                    return;
                                }
                            }
                        };

                        let graph_info = Arc::clone(&state.borrow().graph);
                        let events_info = state.borrow().events_tx.clone();
                        let graph_param = Arc::clone(&state.borrow().graph);
                        let events_param = state.borrow().events_tx.clone();

                        let listener = proxy
                            .add_listener_local()
                            .info(move |info| {
                                let mapped_state = match info.state() {
                                    PwNodeState::Creating => NodeState::Creating,
                                    PwNodeState::Suspended => NodeState::Suspended,
                                    PwNodeState::Idle => NodeState::Idle,
                                    PwNodeState::Running => NodeState::Running,
                                    PwNodeState::Error(_) => NodeState::Error,
                                };
                                if let Ok(mut g) = graph_info.write()
                                    && let Some(node) = g.nodes.get_mut(&node_id)
                                {
                                    node.state = mapped_state;
                                    if let Some(p) = info.props() {
                                        if let Some(desc) = p.get("node.description") {
                                            node.description = desc.to_string();
                                        }
                                        if let Some(app) = p.get("application.name") {
                                            node.app_name = Some(app.to_string());
                                        }
                                        if let Some(media) = p.get("media.name") {
                                            node.media_name = Some(media.to_string());
                                        }
                                    }
                                }
                                let _ = events_info.try_send(PwEvent::GraphChanged);
                            })
                            .param(move |_seq, param_type, _idx, _next, param| {
                                if param_type != ParamType::Props {
                                    return;
                                }
                                let Some(pod) = param else {
                                    return;
                                };
                                let Some(upd) = parse_node_props(pod) else {
                                    return;
                                };
                                if let Ok(mut g) = graph_param.write()
                                    && let Some(node) = g.nodes.get_mut(&node_id)
                                {
                                    if let Some(m) = upd.mute {
                                        node.muted = m;
                                    }
                                    if let Some(vols) = upd.channel_volumes {
                                        if !vols.is_empty() {
                                            node.set_linear_volumes(vols);
                                        }
                                    } else if let Some(v) = upd.volume {
                                        let ch = node.channels.max(1);
                                        node.set_linear_volumes(vec![v; ch]);
                                    }
                                }
                                let _ = events_param.try_send(PwEvent::GraphChanged);
                            })
                            .register();

                        proxy.subscribe_params(&[ParamType::Props]);
                        proxy.enum_params(0, Some(ParamType::Props), 0, u32::MAX);

                        state.borrow_mut().bound_nodes.insert(
                            node_id,
                            BoundNode {
                                proxy,
                                _listener: listener,
                            },
                        );

                        if initial_ready {
                            let st = state.borrow();
                            if kind == NodeKind::PlaybackStream {
                                st.notify(PwEvent::StreamAdded(node_id));
                            } else {
                                st.notify(PwEvent::GraphChanged);
                            }
                        }
                    }
                    ObjectType::Port => {
                        let Some(node_id) =
                            props.get("node.id").and_then(|s| s.parse::<NodeId>().ok())
                        else {
                            return;
                        };
                        let port_id: PortId = global.id;
                        let port = AudioPort {
                            id: port_id,
                            node_id,
                            name: props.get("port.name").unwrap_or("").to_string(),
                            channel: props.get("audio.channel").unwrap_or("").to_string(),
                            is_input: props.get("port.direction") == Some("in"),
                            is_monitor: props.get("port.monitor") == Some("true"),
                        };
                        {
                            let mut st = state.borrow_mut();
                            if let Ok(mut g) = st.graph.write() {
                                g.ports.insert(port_id, port);
                            }
                            st.try_complete_pending_bus_links();
                        }
                    }
                    ObjectType::Link => {
                        let (Some(out_node), Some(out_port), Some(in_node), Some(in_port)) = (
                            props
                                .get("link.output.node")
                                .and_then(|s| s.parse::<NodeId>().ok()),
                            props
                                .get("link.output.port")
                                .and_then(|s| s.parse::<PortId>().ok()),
                            props
                                .get("link.input.node")
                                .and_then(|s| s.parse::<NodeId>().ok()),
                            props
                                .get("link.input.port")
                                .and_then(|s| s.parse::<PortId>().ok()),
                        ) else {
                            return;
                        };
                        let link = AudioLink {
                            id: global.id,
                            output_node_id: out_node,
                            output_port_id: out_port,
                            input_node_id: in_node,
                            input_port_id: in_port,
                            active: true,
                        };
                        let st = state.borrow();
                        if let Ok(mut g) = st.graph.write() {
                            g.links.insert(global.id, link);
                        }
                        if st.initial_ready {
                            st.notify(PwEvent::GraphChanged);
                        }
                    }
                    ObjectType::Metadata => {
                        let Some(meta_name) = props.get("metadata.name") else {
                            return;
                        };
                        if meta_name != "default" && meta_name != "settings" {
                            return;
                        }
                        let proxy: Metadata = {
                            let st = state.borrow();
                            match st.registry.bind(global) {
                                Ok(m) => m,
                                Err(e) => {
                                    debug!("failed to bind Metadata '{meta_name}': {e}");
                                    return;
                                }
                            }
                        };

                        let is_default = meta_name == "default";
                        let graph_meta = Arc::clone(&state.borrow().graph);
                        let events_meta = state.borrow().events_tx.clone();

                        let listener = proxy
                            .add_listener_local()
                            .property(move |subject, key, _type, value| {
                                let Some(key) = key else {
                                    return 0;
                                };
                                trace!(
                                    "metadata property: subject={subject} key={key} val={value:?}"
                                );
                                if is_default {
                                    handle_default_metadata(
                                        &graph_meta,
                                        &events_meta,
                                        subject,
                                        key,
                                        value,
                                    );
                                } else {
                                    handle_settings_metadata(&graph_meta, &events_meta, key, value);
                                }
                                0
                            })
                            .register();

                        let bound = BoundMetadata {
                            proxy,
                            _listener: listener,
                        };
                        let mut st = state.borrow_mut();
                        if is_default {
                            st.default_metadata = Some(bound);
                        } else {
                            st.settings_metadata = Some(bound);
                        }
                    }
                    _ => {}
                }
            }
        })
        .global_remove({
            let state = Rc::clone(&state);
            move |id| {
                let mut st = state.borrow_mut();
                st.bound_nodes.remove(&id);
                st.meter_manager.remove_node(id);
                if let Ok(mut g) = st.graph.write() {
                    g.nodes.remove(&id);
                    g.ports.remove(&id);
                    g.links.remove(&id);
                }
                if st.initial_ready {
                    st.notify(PwEvent::GraphChanged);
                }
            }
        })
        .register();

    // Attach command channel to the PipeWire loop
    let _cmd_attached = cmd_rx.attach(mainloop.loop_(), {
        let state = Rc::clone(&state);
        let mainloop = mainloop.clone();
        move |cmd| match cmd {
            EngineCmd::ApplyAction { action, reply } => {
                state.borrow_mut().apply_action(action, reply);
            }
            EngineCmd::Sync { reply } => {
                let mut st = state.borrow_mut();
                if let Err(err) = st.schedule_sync(PendingSyncKind::Caller(reply)) {
                    warn!("sync failed: {err}");
                }
            }
            EngineCmd::SetMeterTargets(node_ids) => {
                let mut st = state.borrow_mut();
                let targets: Vec<MeterTarget> = st
                    .graph
                    .read()
                    .map(|g| {
                        node_ids
                            .iter()
                            .filter_map(|id| g.nodes.get(id))
                            .map(|n| MeterTarget {
                                node_id: n.id,
                                serial: n.serial,
                                kind: n.kind,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                st.meter_manager.set_targets(&targets);
            }
            EngineCmd::ClearMeters => {
                state.borrow_mut().meter_manager.clear();
            }
            EngineCmd::Shutdown => {
                state.borrow_mut().meter_manager.clear();
                mainloop.quit();
            }
        }
    });

    // Trigger first sync barrier
    if let Err(err) = state
        .borrow_mut()
        .schedule_sync(PendingSyncKind::InitialBurst)
    {
        if let Some(rtx) = ready_tx_cell.borrow_mut().take() {
            let _ = rtx.send(Err(err));
        }
        return;
    }

    mainloop.run();
}

fn parse_metadata_json_name(value: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(value).ok()?;
    v.get("name")?.as_str().map(ToOwned::to_owned)
}

fn handle_default_metadata(
    graph: &Arc<RwLock<AudioGraph>>,
    events: &Sender<PwEvent>,
    subject: u32,
    key: &str,
    value: Option<&str>,
) {
    let Ok(mut g) = graph.write() else {
        return;
    };
    if subject == 0 {
        match key {
            "default.audio.sink" | "default.configured.audio.sink" => {
                if let Some(name) = value.and_then(parse_metadata_json_name) {
                    let changed = g.default_sink_name.as_deref() != Some(name.as_str());
                    g.default_sink_name = Some(name.clone());
                    if changed {
                        let _ = events.try_send(PwEvent::DefaultSinkChanged(name));
                    }
                }
            }
            "default.audio.source" | "default.configured.audio.source" => {
                if let Some(name) = value.and_then(parse_metadata_json_name) {
                    g.default_source_name = Some(name);
                    let _ = events.try_send(PwEvent::GraphChanged);
                }
            }
            _ => {}
        }
    } else if (key == "target.object" || key == "target.node")
        && let Some(node) = g.nodes.get_mut(&subject)
    {
        node.target_object = value
            .filter(|v| !v.is_empty() && *v != "-1")
            .map(ToOwned::to_owned);
        let _ = events.try_send(PwEvent::GraphChanged);
    }
}

fn handle_settings_metadata(
    graph: &Arc<RwLock<AudioGraph>>,
    events: &Sender<PwEvent>,
    key: &str,
    value: Option<&str>,
) {
    let Some(val) = value.and_then(|v| v.parse::<u32>().ok()) else {
        return;
    };
    let Ok(mut g) = graph.write() else {
        return;
    };
    match key {
        "clock.rate" => g.clock.rate = val,
        "clock.quantum" => g.clock.quantum = val,
        "clock.min-quantum" => g.clock.min_quantum = val,
        "clock.max-quantum" => g.clock.max_quantum = val,
        "clock.force-quantum" => g.clock.force_quantum = val,
        "clock.force-rate" => g.clock.force_rate = val,
        _ => return,
    }
    let _ = events.try_send(PwEvent::GraphChanged);
}
