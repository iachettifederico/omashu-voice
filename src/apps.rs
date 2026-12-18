//! Pure per-application voice routing decisions.

use std::collections::{BTreeMap, BTreeSet};

use crate::audio::AppStream;
use crate::params::Settings;

#[derive(Debug, Clone, PartialEq)]
pub struct Voice {
    pub name: String,
    pub settings: Settings,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    EnsureVoice { name: String, settings: Settings },
    Route { stream_id: u32, voice: String },
    Restore { stream_id: u32 },
    RemoveVoice { name: String },
}

pub fn app_name(stream: &AppStream) -> String {
    stream.application_name.clone().unwrap_or_else(|| stream.node_name.clone())
}

/// Computes the minimal set of engine calls needed to make live streams match remembered choices.
/// `current_routes` is GUI-owned state because PipeWire metadata is deliberately write-only here.
pub fn reconcile(
    streams: &[AppStream],
    remembered: &BTreeMap<String, String>,
    voices: &[Voice],
    current_routes: &BTreeMap<u32, String>,
) -> Vec<Action> {
    let available = voices.iter().map(|voice| (voice.name.as_str(), voice)).collect::<BTreeMap<_, _>>();
    let desired = streams.iter().filter_map(|stream| {
        let voice = remembered.get(&app_name(stream))?;
        available.contains_key(voice.as_str()).then(|| (stream.id, voice.clone()))
    }).collect::<BTreeMap<_, _>>();
    let required = desired.values().cloned().collect::<BTreeSet<_>>();
    let mut actions = required.iter().filter(|name| !current_routes.values().any(|current| current == *name)).filter_map(|name| {
        available.get(name.as_str()).map(|voice| Action::EnsureVoice { name: name.clone(), settings: voice.settings })
    }).collect::<Vec<_>>();

    for stream in streams {
        match (current_routes.get(&stream.id), desired.get(&stream.id)) {
            (Some(current), Some(wanted)) if current == wanted => {},
            (_, Some(wanted)) => actions.push(Action::Route { stream_id: stream.id, voice: wanted.clone() }),
            (Some(_), None) => actions.push(Action::Restore { stream_id: stream.id }),
            (None, None) => {},
        }
    }
    for (&stream_id, _) in current_routes.iter().filter(|(id, _)| !desired.contains_key(id) && !streams.iter().any(|stream| stream.id == **id)) {
        actions.push(Action::Restore { stream_id });
    }

    let unused = current_routes.values().filter(|name| !required.contains(*name)).cloned().collect::<BTreeSet<_>>();
    actions.extend(unused.into_iter().map(|name| Action::RemoveVoice { name }));
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(id: u32, app: &str) -> AppStream {
        AppStream { id, node_name: format!("{app}-{id}"), application_name: Some(app.into()), media_name: None, process_id: None }
    }

    fn voice(name: &str) -> Voice { Voice { name: name.into(), settings: Settings::default() } }

    #[test]
    fn remembered_voice_is_ensured_and_routed_for_a_new_stream() {
        let actions = reconcile(&[stream(7, "Firefox")], &BTreeMap::from([("Firefox".into(), "Vader".into())]), &[voice("Vader")], &BTreeMap::new());
        assert_eq!(actions, vec![
            Action::EnsureVoice { name: "Vader".into(), settings: Settings::default() },
            Action::Route { stream_id: 7, voice: "Vader".into() },
        ]);
    }

    #[test]
    fn real_mic_restores_and_removes_an_unused_voice() {
        let actions = reconcile(&[stream(7, "Firefox")], &BTreeMap::new(), &[voice("Vader")], &BTreeMap::from([(7, "Vader".into())]));
        assert_eq!(actions, vec![Action::Restore { stream_id: 7 }, Action::RemoveVoice { name: "Vader".into() }]);
    }

    #[test]
    fn shared_voice_is_ensured_once_and_removed_only_after_every_app_leaves() {
        let streams = [stream(7, "Firefox"), stream(8, "Discord")];
        let remembered = BTreeMap::from([("Firefox".into(), "Vader".into()), ("Discord".into(), "Vader".into())]);
        let actions = reconcile(&streams, &remembered, &[voice("Vader")], &BTreeMap::new());
        assert_eq!(actions, vec![
            Action::EnsureVoice { name: "Vader".into(), settings: Settings::default() },
            Action::Route { stream_id: 7, voice: "Vader".into() },
            Action::Route { stream_id: 8, voice: "Vader".into() },
        ]);
        let actions = reconcile(&[stream(7, "Firefox")], &BTreeMap::new(), &[voice("Vader")], &BTreeMap::from([(7, "Vader".into()), (8, "Vader".into())]));
        assert_eq!(actions, vec![
            Action::Restore { stream_id: 7 },
            Action::Restore { stream_id: 8 },
            Action::RemoveVoice { name: "Vader".into() },
        ]);
    }

    #[test]
    fn unknown_remembered_voice_does_nothing() {
        assert!(reconcile(&[stream(7, "Firefox")], &BTreeMap::from([("Firefox".into(), "Gone".into())]), &[], &BTreeMap::new()).is_empty());
    }

    #[test]
    fn renamed_and_deleted_custom_voices_reroute_or_restore_affected_streams() {
        let stream = stream(7, "Firefox");
        let renamed = reconcile(std::slice::from_ref(&stream), &BTreeMap::from([("Firefox".into(), "New".into())]), &[voice("New")], &BTreeMap::from([(7, "Old".into())]));
        assert_eq!(renamed, vec![
            Action::EnsureVoice { name: "New".into(), settings: Settings::default() },
            Action::Route { stream_id: 7, voice: "New".into() },
            Action::RemoveVoice { name: "Old".into() },
        ]);
        let deleted = reconcile(&[stream], &BTreeMap::new(), &[], &BTreeMap::from([(7, "Old".into())]));
        assert_eq!(deleted, vec![Action::Restore { stream_id: 7 }, Action::RemoveVoice { name: "Old".into() }]);
    }
}
