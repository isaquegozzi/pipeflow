use crate::graph::{AudioGraph, AudioNode, NodeKind};

/// Case-insensitive pattern matching supporting `*` (any chars), `?` (single char),
/// and `|` alternation (e.g. `"Discord|WebRTC*|Chromium"`).
///
/// When a branch contains no `*` or `?`, it matches either exact equality or a
/// case-insensitive substring so queries like `"spotify"` or `"WH-CH520"` work intuitively.
pub fn match_pattern(pattern: &str, text: &str) -> bool {
    let text_lower = text.to_lowercase();
    pattern
        .split('|')
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .any(|branch| {
            let branch_lower = branch.to_lowercase();
            if branch_lower.contains('*') || branch_lower.contains('?') {
                wildcard_match(&branch_lower, &text_lower)
            } else {
                text_lower == branch_lower || text_lower.contains(&branch_lower)
            }
        })
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

/// Check if a node matches a user query across its stable identifiers.
pub fn node_matches(node: &AudioNode, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return false;
    }
    if let Some(bus_slug) = q.strip_prefix("bus:") {
        return node.kind == NodeKind::VirtualSink
            && (node.bus_name.as_deref() == Some(bus_slug)
                || node.name == AudioNode::node_name_for_bus(bus_slug));
    }

    if let Ok(id) = q.parse::<u32>()
        && node.id == id
    {
        return true;
    }

    if match_pattern(q, &node.name) || match_pattern(q, &node.description) {
        return true;
    }
    if let Some(app) = node.app_name.as_deref()
        && match_pattern(q, app)
    {
        return true;
    }
    if let Some(media) = node.media_name.as_deref()
        && match_pattern(q, media)
    {
        return true;
    }
    if let Some(bus) = node.bus_name.as_deref()
        && match_pattern(q, bus)
    {
        return true;
    }
    false
}

/// Resolve a single sink (physical or virtual bus) from a query string.
///
/// Supports `"@default"`, `"bus:<slug>"`, exact `node.name`, ID, glob, or substring.
pub fn resolve_sink<'a>(graph: &'a AudioGraph, query: &str) -> Option<&'a AudioNode> {
    let q = query.trim();
    if q.eq_ignore_ascii_case("@default") {
        return graph.default_sink();
    }
    if let Some(bus_slug) = q.strip_prefix("bus:") {
        return graph.bus_by_name(bus_slug);
    }

    // Priority 1: exact node.name match
    if let Some(node) = graph.sinks().into_iter().find(|n| n.name == q) {
        return Some(node);
    }
    // Priority 2: exact description or bus slug match (case-insensitive)
    if let Some(node) = graph.sinks().into_iter().find(|n| {
        n.description.eq_ignore_ascii_case(q)
            || n.bus_name
                .as_deref()
                .is_some_and(|b| b.eq_ignore_ascii_case(q))
    }) {
        return Some(node);
    }
    // Priority 3: wildcard / substring match (preferring physical sinks unless bus requested)
    graph
        .physical_sinks()
        .into_iter()
        .chain(graph.virtual_buses())
        .find(|n| node_matches(n, q))
}

/// Resolve a physical sink (never returning a virtual bus, to avoid routing loops).
pub fn resolve_physical_sink<'a>(
    graph: &'a AudioGraph,
    query: &str,
    preferred_default_name: Option<&str>,
) -> Option<&'a AudioNode> {
    let q = query.trim();
    if q.eq_ignore_ascii_case("@default") {
        if let Some(pref) = preferred_default_name
            && let Some(n) = graph
                .node_by_name(pref)
                .filter(|n| n.kind == NodeKind::Sink)
        {
            return Some(n);
        }
        if let Some(def) = graph.default_sink().filter(|n| n.kind == NodeKind::Sink) {
            return Some(def);
        }
        return graph.physical_sinks().into_iter().next();
    }

    if let Some(node) = graph.physical_sinks().into_iter().find(|n| n.name == q) {
        return Some(node);
    }
    graph
        .physical_sinks()
        .into_iter()
        .find(|n| node_matches(n, q))
}

/// Resolve the first available sink from an ordered fallback list.
pub fn resolve_sink_fallback<'a>(
    graph: &'a AudioGraph,
    candidates: &[String],
) -> Option<&'a AudioNode> {
    candidates.iter().find_map(|c| resolve_sink(graph, c))
}

/// Resolve a single audio source from a query string (`@default`, exact, glob, substring).
pub fn resolve_source<'a>(graph: &'a AudioGraph, query: &str) -> Option<&'a AudioNode> {
    let q = query.trim();
    if q.eq_ignore_ascii_case("@default") {
        return graph.default_source();
    }
    if let Some(node) = graph.sources().into_iter().find(|n| n.name == q) {
        return Some(node);
    }
    graph.sources().into_iter().find(|n| node_matches(n, q))
}

/// Resolve the first available source from an ordered fallback list.
pub fn resolve_source_fallback<'a>(
    graph: &'a AudioGraph,
    candidates: &[String],
) -> Option<&'a AudioNode> {
    candidates.iter().find_map(|c| resolve_source(graph, c))
}

/// Resolve all playback streams matching a query (an app like Firefox may have multiple streams).
pub fn resolve_playback_streams<'a>(graph: &'a AudioGraph, query: &str) -> Vec<&'a AudioNode> {
    graph
        .playback_streams()
        .into_iter()
        .filter(|n| node_matches(n, query))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MockAudioBackend;

    #[test]
    fn glob_and_alternation_matching() {
        assert!(match_pattern(
            "bluez_output.30_53_*",
            "bluez_output.30_53_C1_D8_6B_1B.1"
        ));
        assert!(match_pattern("Discord|WebRTC*", "WebRTC VoiceEngine"));
        assert!(match_pattern("spotify", "Spotify"));
        assert!(!match_pattern("reaper", "Spotify"));
    }

    #[test]
    fn fallback_chain_picks_first_present_device() {
        let graph = MockAudioBackend::demo_fixture().graph().clone();
        let candidates = vec![
            "alsa_output.missing-interface*".to_string(),
            "bluez_output.30_53_*".to_string(),
            "alsa_output.pci-*".to_string(),
        ];
        let sink = resolve_sink_fallback(&graph, &candidates).unwrap();
        assert_eq!(sink.description, "WH-CH520");
    }

    #[test]
    fn bus_prefix_resolves_virtual_sink() {
        let graph = MockAudioBackend::demo_fixture().graph().clone();
        let bus = resolve_sink(&graph, "bus:music").unwrap();
        assert_eq!(bus.kind, NodeKind::VirtualSink);
        assert_eq!(bus.bus_name.as_deref(), Some("music"));
    }
}
