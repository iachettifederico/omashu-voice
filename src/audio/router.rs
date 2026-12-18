//! Pure routing state for per-app voices: which streams this engine moved, each stream's
//! original `target.object`, and routes requested before the initial metadata snapshot.
//!
//! The original target is remembered for the whole lifetime of a stream, not read from
//! metadata at the moment of a route: metadata events can be delayed echoes of this
//! engine's own earlier writes. Only a non-Omashu value observed while this engine is not
//! moving the stream counts as the user's own choice and replaces the remembered original.

use std::collections::BTreeMap;

use super::{MetadataOperation, MovedStreams, is_omashu_source_name, should_clear_startup_target};

#[derive(Default)]
pub(super) struct Router {
    moved: MovedStreams,
    /// Last `target.object` value seen per subject, used by the one-shot startup cleanup.
    observed: BTreeMap<u32, Option<String>>,
    /// Each stream's original target (None = unset), kept until the stream disappears.
    originals: BTreeMap<u32, Option<String>>,
    /// True once the initial metadata snapshot has been received.
    ready: bool,
    /// Routes requested before the snapshot, replayed in order once it completes.
    pending: Vec<(u32, Option<String>)>,
}

impl Router {
    /// Records a `target.object` metadata event (or initial snapshot entry) for `subject`.
    pub(super) fn observe(&mut self, subject: u32, value: Option<String>) {
        let ours = value.as_deref().is_some_and(is_omashu_source_name);
        if !ours && !self.moved.targets.contains_key(&subject) {
            // A real choice (or the echo of a restore, which equals the original anyway).
            self.originals.insert(subject, value.clone());
        }
        self.observed.insert(subject, value);
    }

    /// Routes `stream_id` to `target`, or back to its original target with `None`.
    /// Before the initial snapshot the route is queued and nothing is written.
    pub(super) fn route(&mut self, stream_id: u32, target: Option<String>) -> Vec<MetadataOperation> {
        if !self.ready {
            self.pending.push((stream_id, target));
            return Vec::new();
        }
        let original = self.originals.get(&stream_id).cloned().flatten();
        self.moved.route(stream_id, target, original).into_iter().collect()
    }

    /// Marks the initial metadata snapshot complete: clears stale Omashu targets left by a
    /// crash (once), then replays routes queued before the snapshot.
    pub(super) fn snapshot_complete(&mut self) -> Vec<MetadataOperation> {
        if self.ready {
            return Vec::new();
        }
        self.ready = true;
        let stale: Vec<u32> = self
            .observed
            .iter()
            .filter(|(subject, target)| should_clear_startup_target(self.moved.targets.contains_key(subject), target.as_deref()))
            .map(|(subject, _)| *subject)
            .collect();
        let mut operations = Vec::new();
        for stream_id in stale {
            // The pre-crash original is unknown; the stream falls back to the default source.
            self.originals.insert(stream_id, None);
            self.observed.insert(stream_id, None);
            operations.push(MetadataOperation::ClearTarget { stream_id });
        }
        for (stream_id, target) in std::mem::take(&mut self.pending) {
            operations.extend(self.route(stream_id, target));
        }
        operations
    }

    /// Restores every stream currently routed to the `target` voice source.
    pub(super) fn restore_target(&mut self, target: &str) -> Vec<MetadataOperation> {
        self.moved.restore_target(target)
    }

    /// Restores every moved stream (engine shutdown).
    pub(super) fn restore_all(&mut self) -> Vec<MetadataOperation> {
        self.moved.restore_all()
    }

    /// Forgets a stream that disappeared, so a reused node id starts from scratch.
    pub(super) fn stream_removed(&mut self, stream_id: u32) {
        self.moved.remove(stream_id);
        self.originals.remove(&stream_id);
        self.observed.remove(&stream_id);
        self.pending.retain(|(id, _)| *id != stream_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(stream_id: u32, target: &str) -> MetadataOperation {
        MetadataOperation::SetTarget { stream_id, target: target.into() }
    }

    fn ready_router() -> Router {
        let mut router = Router::default();
        assert!(router.snapshot_complete().is_empty());
        router
    }

    #[test]
    fn first_route_before_snapshot_preserves_explicit_original() {
        let mut router = Router::default();
        // The route arrives before the initial metadata snapshot: nothing is written yet.
        assert!(router.route(7, Some("omashu-voice-a".into())).is_empty());
        router.observe(7, Some("non-default-mic".into()));
        // Completing the snapshot replays the queued route.
        assert_eq!(router.snapshot_complete(), vec![set(7, "omashu-voice-a")]);
        assert_eq!(router.route(7, None), vec![set(7, "non-default-mic")]);
    }

    #[test]
    fn restore_then_reroute_before_echo_preserves_original() {
        let mut router = Router::default();
        router.observe(7, Some("non-default-mic".into()));
        assert!(router.snapshot_complete().is_empty());
        router.route(7, Some("omashu-voice-a".into()));
        router.observe(7, Some("omashu-voice-a".into()));
        router.route(7, None);
        // The restore is queued; its metadata echo has not arrived.
        router.route(7, Some("omashu-voice-b".into()));
        assert_eq!(router.restore_all(), vec![set(7, "non-default-mic")]);
    }

    #[test]
    fn late_echo_of_an_own_route_never_becomes_the_original() {
        let mut router = ready_router();
        router.route(7, Some("omashu-voice-a".into()));
        router.route(7, None);
        // Echo of the earlier route A arrives after the restore was written.
        router.observe(7, Some("omashu-voice-a".into()));
        router.route(7, Some("omashu-voice-b".into()));
        assert_eq!(router.restore_all(), vec![MetadataOperation::ClearTarget { stream_id: 7 }]);
    }

    #[test]
    fn a_user_choice_made_while_not_moved_becomes_the_new_original() {
        let mut router = ready_router();
        router.observe(7, Some("mic-1".into()));
        router.route(7, Some("omashu-voice-a".into()));
        router.route(7, None);
        // The user picks another mic in pavucontrol while the app is on its real mic.
        router.observe(7, Some("mic-2".into()));
        router.route(7, Some("omashu-voice-a".into()));
        assert_eq!(router.route(7, None), vec![set(7, "mic-2")]);
    }

    #[test]
    fn startup_cleanup_clears_only_untracked_omashu_entries_and_then_replays() {
        let mut router = Router::default();
        router.observe(5, Some("omashu-voice-old".into()));
        router.observe(6, Some("usb-mic".into()));
        router.observe(7, None);
        router.route(6, Some("omashu-voice-a".into()));
        assert_eq!(
            router.snapshot_complete(),
            vec![MetadataOperation::ClearTarget { stream_id: 5 }, set(6, "omashu-voice-a")],
        );
        // Cleanup runs once: a later Omashu value is never cleared by the router itself.
        router.observe(9, Some("omashu-voice-a".into()));
        assert!(router.snapshot_complete().is_empty());
        assert_eq!(router.restore_all(), vec![set(6, "usb-mic")]);
    }

    #[test]
    fn removed_streams_forget_everything_including_queued_routes() {
        let mut router = Router::default();
        router.route(7, Some("omashu-voice-a".into()));
        router.stream_removed(7);
        assert!(router.snapshot_complete().is_empty());

        let mut router = ready_router();
        router.observe(8, Some("usb-mic".into()));
        router.route(8, Some("omashu-voice-a".into()));
        router.stream_removed(8);
        assert!(router.restore_all().is_empty());
        // A new stream reusing the id starts from scratch.
        router.route(8, Some("omashu-voice-a".into()));
        assert_eq!(router.route(8, None), vec![MetadataOperation::ClearTarget { stream_id: 8 }]);
    }

    #[test]
    fn restore_target_restores_only_streams_on_that_voice() {
        let mut router = ready_router();
        router.observe(1, Some("mic-1".into()));
        router.route(1, Some("omashu-voice-a".into()));
        router.route(2, Some("omashu-voice-b".into()));
        assert_eq!(router.restore_target("omashu-voice-a"), vec![set(1, "mic-1")]);
        assert_eq!(router.restore_all(), vec![MetadataOperation::ClearTarget { stream_id: 2 }]);
    }
}
