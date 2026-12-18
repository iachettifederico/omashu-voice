//! Pure routing state for per-app voices: which streams this engine moved, each stream's
//! original `target.object`, and routes requested before the initial metadata snapshot.
//!
//! The original target is remembered for the whole lifetime of a stream, not read from
//! metadata at the moment of a route: metadata events can be delayed echoes of this
//! engine's own earlier writes. Every write this router emits is recorded as an expected
//! echo; any other value observed while the stream is not moved is the user's own choice
//! (even the main "Omashu Voice" mic) and replaces the remembered original.

use std::collections::{BTreeMap, VecDeque};

use super::{MetadataOperation, MovedStreams, should_clear_startup_target};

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
    /// Values this router wrote per subject whose metadata echo has not arrived yet, oldest first.
    expected: BTreeMap<u32, VecDeque<Option<String>>>,
}

impl Router {
    /// Records a `target.object` metadata event (or initial snapshot entry) for `subject`.
    pub(super) fn observe(&mut self, subject: u32, value: Option<String>) {
        let own_echo = self.expected.get_mut(&subject).is_some_and(|queue| {
            // Earlier writes without an echo (no-op sets) are dropped with the matched one.
            queue.iter().position(|written| *written == value).map(|index| queue.drain(..=index)).is_some()
        });
        if !own_echo && !self.moved.targets.contains_key(&subject) {
            self.originals.insert(subject, value.clone());
        }
        self.observed.insert(subject, value);
    }

    /// Drops writes that would not change the value, and records the rest as expected echoes.
    /// PipeWire emits no event for a write of the value already present, so a recorded no-op
    /// would wait forever and later swallow a genuine identical user choice.
    fn emit(&mut self, operations: Vec<MetadataOperation>) -> Vec<MetadataOperation> {
        operations
            .into_iter()
            .filter(|operation| {
                let (stream_id, value) = match operation {
                    MetadataOperation::SetTarget { stream_id, target } => (*stream_id, Some(target.clone())),
                    MetadataOperation::ClearTarget { stream_id } => (*stream_id, None),
                };
                if self.effective(stream_id) == value {
                    return false;
                }
                self.expected.entry(stream_id).or_default().push_back(value);
                true
            })
            .collect()
    }

    /// The value metadata will hold once pending own writes land: the latest pending write,
    /// else the last observed value (absent means unset).
    fn effective(&self, stream_id: u32) -> Option<String> {
        match self.expected.get(&stream_id).and_then(VecDeque::back) {
            Some(pending) => pending.clone(),
            None => self.observed.get(&stream_id).cloned().flatten(),
        }
    }

    /// Routes `stream_id` to `target`, or back to its original target with `None`.
    /// Before the initial snapshot the route is queued and nothing is written.
    pub(super) fn route(&mut self, stream_id: u32, target: Option<String>) -> Vec<MetadataOperation> {
        if !self.ready {
            self.pending.push((stream_id, target));
            return Vec::new();
        }
        let original = self.originals.get(&stream_id).cloned().flatten();
        let operations = self.moved.route(stream_id, target, original).into_iter().collect();
        self.emit(operations)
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
            operations.push(MetadataOperation::ClearTarget { stream_id });
        }
        let mut operations = self.emit(operations);
        for (stream_id, target) in std::mem::take(&mut self.pending) {
            operations.extend(self.route(stream_id, target));
        }
        operations
    }

    /// Restores every stream currently routed to the `target` voice source.
    /// Queued routes to that voice are cancelled too: its source is about to disappear.
    pub(super) fn restore_target(&mut self, target: &str) -> Vec<MetadataOperation> {
        self.pending.retain(|(_, queued)| queued.as_deref() != Some(target));
        let operations = self.moved.restore_target(target);
        self.emit(operations)
    }

    /// Restores every moved stream (engine shutdown).
    pub(super) fn restore_all(&mut self) -> Vec<MetadataOperation> {
        let operations = self.moved.restore_all();
        self.emit(operations)
    }

    /// Forgets a stream that disappeared, so a reused node id starts from scratch.
    pub(super) fn stream_removed(&mut self, stream_id: u32) {
        self.moved.remove(stream_id);
        self.originals.remove(&stream_id);
        self.observed.remove(&stream_id);
        self.expected.remove(&stream_id);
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

#[cfg(test)]
mod verifier_regressions {
    use super::*;

    fn set(target: &str) -> MetadataOperation {
        MetadataOperation::SetTarget { stream_id: 7, target: target.into() }
    }

    fn ready() -> Router {
        let mut router = Router::default();
        assert!(router.snapshot_complete().is_empty());
        router
    }

    // S2.6: a legitimate user choice must not be classified as an own echo.
    #[test]
    fn manual_omashu_original_is_restored() {
        let mut router = ready();
        router.observe(7, Some("omashu-voice".into()));
        router.route(7, Some("omashu-voice-a".into()));
        assert_eq!(router.route(7, None), vec![set("omashu-voice")]);
    }

    // S2.4/S2.6: removal must also cancel routes not yet applied.
    #[test]
    fn removed_voice_cannot_be_routed_after_snapshot() {
        let mut router = Router::default();
        router.observe(7, Some("usb-mic".into()));
        let mut writes = router.route(7, Some("omashu-voice-a".into()));
        writes.extend(router.restore_target("omashu-voice-a"));
        writes.extend(router.snapshot_complete());
        assert!(
            writes.last().is_none_or(|op| *op != set("omashu-voice-a")),
            "removed voice must never become the final route"
        );
        assert!(router.restore_all().is_empty());
    }

    // S2.6: restore echoes arriving during the next move are harmless.
    #[test]
    fn delayed_restore_echo_after_reroute_keeps_original() {
        let mut router = ready();
        router.observe(7, Some("usb-mic".into()));
        router.route(7, Some("omashu-voice-a".into()));
        router.route(7, None);
        router.route(7, Some("omashu-voice-b".into()));
        router.observe(7, Some("usb-mic".into()));
        assert_eq!(router.restore_all(), vec![set("usb-mic")]);
    }

    // S2.6: the stated rule preserves the pre-move original.
    #[test]
    fn external_change_while_moved_keeps_pre_move_original() {
        let mut router = ready();
        router.observe(7, Some("usb-mic".into()));
        router.route(7, Some("omashu-voice-a".into()));
        router.observe(7, Some("headset-mic".into()));
        assert_eq!(router.restore_all(), vec![set("usb-mic")]);
    }

    // S2.6: neither stale original nor moved state survives ID reuse.
    #[test]
    fn reused_id_uses_new_stream_original() {
        let mut router = ready();
        router.observe(7, Some("usb-mic".into()));
        router.route(7, Some("omashu-voice-a".into()));
        router.stream_removed(7);
        router.observe(7, Some("headset-mic".into()));
        router.route(7, Some("omashu-voice-b".into()));
        assert_eq!(router.restore_all(), vec![set("headset-mic")]);
    }

    // S2.6: Engine exits immediately when this restore list is empty.
    #[test]
    fn quit_before_snapshot_has_no_applied_routes_to_restore() {
        let mut router = Router::default();
        router.observe(7, Some("usb-mic".into()));
        assert!(router.route(7, Some("omashu-voice-a".into())).is_empty());
        assert!(router.restore_all().is_empty());
    }

    // S2.4: repeated completion cannot clear an active route.
    #[test]
    fn duplicate_completion_preserves_live_route() {
        let mut router = ready();
        router.observe(7, Some("usb-mic".into()));
        router.route(7, Some("omashu-voice-a".into()));
        router.observe(7, Some("omashu-voice-a".into()));
        assert!(router.snapshot_complete().is_empty());
        assert_eq!(router.restore_all(), vec![set("usb-mic")]);
    }
}

#[cfg(test)]
mod independent_noop_regression {
    use super::*;

    // From the fresh review (L15). The restore at step 4 would write the value already in
    // metadata; PipeWire emits no event for that, so the router skips the write instead of
    // waiting for an echo that never comes (the reviewer's version expected it emitted).
    #[test]
    fn no_op_restore_must_not_swallow_later_user_choice() {
        let mut router = Router::default();
        assert!(router.snapshot_complete().is_empty());

        router.observe(7, Some("usb-mic".into()));
        router.route(7, Some("omashu-voice-a".into()));
        router.observe(7, Some("omashu-voice-a".into()));

        // A user changes the target while moved; restoring USB is now a no-op.
        router.observe(7, Some("usb-mic".into()));
        assert!(router.route(7, None).is_empty(), "a no-op restore writes nothing");

        // These are genuine user choices while NOT moved.
        router.observe(7, Some("headset-mic".into()));
        router.observe(7, Some("usb-mic".into()));

        router.route(7, Some("omashu-voice-b".into()));
        assert_eq!(
            router.restore_all(),
            vec![MetadataOperation::SetTarget { stream_id: 7, target: "usb-mic".into() }]
        );
    }

    // Every write the router emits changes the effective value (latest pending own write,
    // else the last observed value), so PipeWire answers each one with exactly one event.
    #[test]
    fn writes_equal_to_the_current_value_are_skipped() {
        let mut router = Router::default();
        assert!(router.snapshot_complete().is_empty());
        router.observe(7, Some("usb-mic".into()));
        router.route(7, Some("omashu-voice-a".into()));
        // Route to A again before its echo: A is already the pending value.
        assert!(router.route(7, Some("omashu-voice-a".into())).is_empty());
        router.observe(7, Some("omashu-voice-a".into()));
        assert_eq!(
            router.route(7, None),
            vec![MetadataOperation::SetTarget { stream_id: 7, target: "usb-mic".into() }]
        );
        // Unset original on a never-observed stream: restoring writes nothing new.
        router.route(8, Some("omashu-voice-a".into()));
        router.observe(8, Some("omashu-voice-a".into()));
        assert_eq!(router.route(8, None), vec![MetadataOperation::ClearTarget { stream_id: 8 }]);
    }
}
