use std::io::Cursor;

use libspa::param::ParamType;
use libspa::param::audio::{AudioFormat, AudioInfoRaw};
use libspa::pod::deserialize::PodDeserializer;
use libspa::pod::serialize::PodSerializer;
use libspa::pod::{Object, Pod, Property, Value, ValueArray};
use libspa::sys as spa_sys;
use libspa::utils::SpaTypes;

/// Decoded subset of a PipeWire `SPA_PARAM_Props` pod relevant to mixing.
#[derive(Debug, Clone, Default)]
pub struct NodePropsUpdate {
    pub volume: Option<f32>,
    pub channel_volumes: Option<Vec<f32>>,
    pub mute: Option<bool>,
}

/// Parse a `SPA_PARAM_Props` pod emitted by a PipeWire `Node` listener.
pub fn parse_node_props(pod: &Pod) -> Option<NodePropsUpdate> {
    let (_, value) = PodDeserializer::deserialize_any_from(pod.as_bytes()).ok()?;
    let Value::Object(obj) = value else {
        return None;
    };

    let mut update = NodePropsUpdate::default();
    for prop in obj.properties {
        match prop.key {
            spa_sys::SPA_PROP_mute => {
                if let Value::Bool(m) = prop.value {
                    update.mute = Some(m);
                }
            }
            spa_sys::SPA_PROP_volume => {
                if let Value::Float(v) = prop.value {
                    update.volume = Some(v);
                }
            }
            spa_sys::SPA_PROP_channelVolumes => {
                if let Value::ValueArray(ValueArray::Float(vols)) = prop.value {
                    update.channel_volumes = Some(vols);
                }
            }
            _ => {}
        }
    }
    Some(update)
}

/// Build a `SPA_PARAM_Props` POD that sets linear `channelVolumes` on a node.
pub fn build_channel_volumes_pod(volumes_linear: &[f32]) -> Result<Vec<u8>, String> {
    let obj = Value::Object(Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![Property::new(
            spa_sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(volumes_linear.to_vec())),
        )],
    });
    serialize_value(&obj)
}

/// Build a `SPA_PARAM_Props` POD that sets `mute` on a node.
pub fn build_mute_pod(muted: bool) -> Result<Vec<u8>, String> {
    let obj = Value::Object(Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![Property::new(spa_sys::SPA_PROP_mute, Value::Bool(muted))],
    });
    serialize_value(&obj)
}

/// Build an `EnumFormat` POD requesting interleaved `F32LE` audio for level monitoring.
pub fn build_monitor_format_pod(channels: u32, rate: u32) -> Result<Vec<u8>, String> {
    let mut audio_info = AudioInfoRaw::new();
    audio_info.set_format(AudioFormat::F32LE);
    if channels > 0 {
        audio_info.set_channels(channels);
    }
    if rate > 0 {
        audio_info.set_rate(rate);
    }
    let obj = Value::Object(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: audio_info.into(),
    });
    serialize_value(&obj)
}

fn serialize_value(val: &Value) -> Result<Vec<u8>, String> {
    let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), val)
        .map_err(|e| format!("failed to serialize SPA POD: {e:?}"))?;
    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn props_pod_roundtrip() {
        let vol_bytes = build_channel_volumes_pod(&[0.5, 0.5]).unwrap();
        let pod = Pod::from_bytes(&vol_bytes).unwrap();
        let parsed = parse_node_props(pod).unwrap();
        assert_eq!(parsed.channel_volumes, Some(vec![0.5, 0.5]));
        assert_eq!(parsed.mute, None);

        let mute_bytes = build_mute_pod(true).unwrap();
        let pod = Pod::from_bytes(&mute_bytes).unwrap();
        let parsed = parse_node_props(pod).unwrap();
        assert_eq!(parsed.mute, Some(true));
    }
}
