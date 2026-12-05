use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossbeam_channel::{select, unbounded};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use pipeflow_core::{AudioBackend, PipeflowConfig, ProfilePlanner};
use pipeflow_pw::{PipeWireBackend, PwEvent};
use tracing::{info, warn};

/// Run the lightweight, event-driven PipeFlow background daemon.
///
/// Reacts to PipeWire graph events (new app streams, default sink switches) and
/// live edits to `profiles.toml` to reconcile virtual buses and enforce persistent
/// routing rules without polling.
pub fn run_daemon(config_path: &Path, demo: bool) -> Result<()> {
    if demo {
        info!("pipeflow daemon started in --demo mode (nothing to watch); exiting cleanly.");
        return Ok(());
    }

    let mut backend = PipeWireBackend::connect().context("failed to connect to PipeWire")?;
    let mut config = PipeflowConfig::load_or_default(config_path)?;

    info!(
        "pipeflow daemon started (config: {}, buses: {}, rules: {})",
        config_path.display(),
        config.virtual_buses.len(),
        config.routing_rules.len()
    );

    // Initial reconciliation on startup
    reconcile(&mut backend, &config);

    // Watch the config directory so atomic renames of profiles.toml trigger reloads cleanly
    let (fs_tx, fs_rx) = unbounded::<notify::Result<Event>>();
    let mut _watcher: Option<RecommendedWatcher> = None;
    if let Some(parent) = config_path.parent() {
        let _ = std::fs::create_dir_all(parent);
        match notify::recommended_watcher(move |res| {
            let _ = fs_tx.send(res);
        }) {
            Ok(mut watcher) => {
                if let Err(err) = watcher.watch(parent, RecursiveMode::NonRecursive) {
                    warn!(
                        "could not watch config directory {}: {err}",
                        parent.display()
                    );
                } else {
                    _watcher = Some(watcher);
                }
            }
            Err(err) => warn!("could not initialize filesystem watcher: {err}"),
        }
    }

    let mut last_reconcile = Instant::now();
    let pw_events = backend.events().clone();

    loop {
        select! {
            recv(pw_events) -> msg => {
                match msg {
                    Ok(PwEvent::StreamAdded(id)) => {
                        info!("new audio stream detected (node {id}); checking routing rules");
                        reconcile(&mut backend, &config);
                        last_reconcile = Instant::now();
                    }
                    Ok(PwEvent::DefaultSinkChanged(sink)) => {
                        info!("default sink changed to '{sink}'; reconciling @default virtual buses");
                        reconcile(&mut backend, &config);
                        last_reconcile = Instant::now();
                    }
                    Ok(PwEvent::GraphChanged) => {
                        // Debounce minor volume/state churn; re-check if >1s since last pass
                        if last_reconcile.elapsed() > Duration::from_secs(2) {
                            reconcile(&mut backend, &config);
                            last_reconcile = Instant::now();
                        }
                    }
                    Err(_) => {
                        warn!("PipeWire event channel closed; stopping daemon");
                        break;
                    }
                }
            }
            recv(fs_rx) -> msg => {
                if let Ok(Ok(event)) = msg {
                    let touches_config = event.paths.iter().any(|p| p == config_path);
                    if touches_config {
                        match PipeflowConfig::load_or_default(config_path) {
                            Ok(new_cfg) => {
                                info!("reloaded {}", config_path.display());
                                config = new_cfg;
                                reconcile(&mut backend, &config);
                                last_reconcile = Instant::now();
                            }
                            Err(err) => warn!("ignoring invalid config reload: {err}"),
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn reconcile(backend: &mut PipeWireBackend, config: &PipeflowConfig) {
    if config.virtual_buses.is_empty() && config.routing_rules.is_empty() {
        return;
    }
    let Ok(graph) = backend.snapshot() else {
        return;
    };
    let plan = ProfilePlanner::plan_routing_rules(&graph, config);
    if plan.is_empty() {
        return;
    }
    match backend.apply_plan(&plan) {
        Ok(report) => {
            if report.applied > 0 {
                info!("daemon reconciled {} action(s)", report.applied);
            }
            for w in report.warnings {
                warn!("{w}");
            }
        }
        Err(err) => warn!("daemon reconciliation error: {err}"),
    }
}
