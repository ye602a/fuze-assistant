use super::*;
use crate::desktop::Status;

#[test]
fn recovered_inference_cause_reaches_final_issue_payload() {
    use crate::runtime_log::WorkerFailure;
    let mut tracker = Tracker::with_revision(43, Some(revision("111111111111")));
    tracker.observe(state(Phase::Playing), 0);
    let mut fault = state(Phase::Playing);
    fault.ocr = Ocr::Failed;
    fault.issue = Issue::Ocr;
    fault.worker_failure = Some(WorkerFailure::RecoveredUseNextFrame);
    fault.worker_cause = Some(WorkerFailure::InferenceExecution);
    tracker.observe(fault, 10);
    tracker.observe(state(Phase::Playing), 20);
    let report = tracker.observe(state(Phase::PostGame), 30).unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&report.payload().unwrap()).unwrap();
    assert!(payload["body"]
        .as_str()
        .unwrap()
        .contains("inference-execution"));
    assert!(payload["body"]
        .as_str()
        .unwrap()
        .contains("recovered-use-next-frame"));
}

fn revision(value: &str) -> crate::build_identity::Revision {
    value.to_owned().try_into().unwrap()
}
fn recovery_rows(runtime: Option<&str>) -> serde_json::Value {
    use crate::runtime_log::{Event as LogEvent, Record};
    let row = |phase, elapsed_ms, event| Record {
        schema: 1,
        runtime_revision: runtime.map(revision),
        event,
        elapsed_ms,
        state: state(phase),
        dropped: 0,
    };
    serde_json::json!({"records":[row(Phase::Loading,10,LogEvent::Start),row(Phase::Playing,20,LogEvent::State),row(Phase::PostGame,30,LogEvent::State)]})
}

#[test]
fn live_fault_and_final_issue_keep_the_recording_build() {
    let mut tracker = Tracker::with_revision(42, Some(revision("111111111111")));
    let mut playing = state(Phase::Playing);
    tracker.observe(playing.clone(), 0);
    playing.capture = Capture::Failed;
    let fault = tracker.observe(playing, 10).unwrap();
    let final_report = tracker.observe(state(Phase::PostGame), 20).unwrap();
    assert_eq!(fault.id, final_report.id);
    for report in [&fault, &final_report] {
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["packageRevision"], "111111111111");
        assert_eq!(value["runtimeRevision"], "111111111111");
        let payload: serde_json::Value =
            serde_json::from_slice(&report.payload().unwrap()).unwrap();
        assert!(payload["body"].as_str().unwrap().contains("111111111111"));
    }
    let mut store = Store::default();
    store.enqueue(fault).unwrap();
    let mut api = FakeApi::default();
    upload(&mut store, 0, |_| Ok(()), &mut api).unwrap();
    // Persistence/restart must retain the source build and the existing issue number.
    let mut restored: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    restored.enqueue(final_report).unwrap();
    upload(&mut restored, 0, |_| Ok(()), &mut api).unwrap();
    assert_eq!(api.calls, vec![None, Some(42)]);
}

#[test]
fn exporter_upgrade_preserves_legacy_receipt_and_unknown_runtime() {
    let first = recover_with_revision(recovery_rows(None), Some(revision("111111111111"))).unwrap();
    let second =
        recover_with_revision(recovery_rows(None), Some(revision("222222222222"))).unwrap();
    assert_eq!(first.id, "02dea9293ba7aa6ee26dcd4550863baf");
    assert_eq!(first.id, second.id);
    assert!(second.runtime_revision.is_none());
    assert_eq!(second.package_revision, Some(revision("222222222222")));
    // Exact old receipt shape, created before either identity field existed.
    let mut store: Store = serde_json::from_value(serde_json::json!({
        "enabled":false, "entries":[], "latest_issue":null,
        "recovered_receipt":["02dea9293ba7aa6ee26dcd4550863baf",42]
    }))
    .unwrap();
    assert_eq!(store.enqueue(second), Err("feedback-already-sent"));
    assert!(store.entries.is_empty());
    assert_eq!(store.latest_issue, Some(42));
}

#[test]
fn recovering_new_logs_with_new_exporter_never_reposts_uncertain_upload() {
    let first = recover_with_revision(
        recovery_rows(Some("111111111111")),
        Some(revision("222222222222")),
    )
    .unwrap();
    let second = recover_with_revision(
        recovery_rows(Some("111111111111")),
        Some(revision("333333333333")),
    )
    .unwrap();
    assert_eq!(first.id, second.id);
    assert_eq!(second.runtime_revision, Some(revision("111111111111")));
    let mut store = Store::default();
    store.enqueue(first).unwrap();
    let mut api = FakeApi {
        fail: Some("feedback-network"),
        ..Default::default()
    };
    let snapshots = std::cell::RefCell::new(Vec::new());
    assert_eq!(
        upload(
            &mut store,
            0,
            |s| {
                snapshots.borrow_mut().push(serde_json::to_vec(s).unwrap());
                Ok(())
            },
            &mut api
        ),
        Err("feedback-network")
    );
    store = serde_json::from_slice(snapshots.borrow().last().unwrap()).unwrap();
    store.enqueue(second.clone()).unwrap();
    assert_eq!(store.entries.len(), 1);
    assert!(store.entries[0].uncertain);
    api.fail = None;
    assert_eq!(
        upload(&mut store, 0, |_| Ok(()), &mut api),
        Err("feedback-uncertain")
    );
    assert_eq!(api.calls, vec![None]); // A missing lookup result is not permission to POST again.
    api.found = Some(42);
    upload(&mut store, 0, |_| Ok(()), &mut api).unwrap();
    assert_eq!(api.calls, vec![None, Some(42)]);
    store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    assert_eq!(store.enqueue(second), Err("feedback-already-sent"));
    assert!(store.entries.is_empty());
}

#[test]
fn old_queued_reports_are_readable_without_inventing_a_build() {
    let mut tracker = Tracker::with_nonce(55);
    tracker.observe(state(Phase::Playing), 0);
    let mut legacy = serde_json::to_value(tracker.finish().unwrap()).unwrap();
    assert!(legacy.get("packageRevision").is_none());
    assert!(legacy.get("runtimeRevision").is_none());
    let mut store: Store = serde_json::from_value(serde_json::json!({
        "enabled":true, "entries":[{"report":legacy,"issue":42,"uncertain":false,"sent":false}],
        "latest_issue":42
    }))
    .unwrap();
    assert!(store.entries[0].report.package_revision.is_none());
    assert!(store.entries[0].report.runtime_revision.is_none());
    let mut api = FakeApi::default();
    upload(&mut store, 0, |_| Ok(()), &mut api).unwrap();
    assert_eq!(api.calls, vec![Some(42)]);
    for key in ["packageRevision", "runtimeRevision"] {
        legacy[key] = serde_json::json!("private-do-not-upload");
        assert!(serde_json::from_value::<Report>(legacy.clone()).is_err());
        legacy.as_object_mut().unwrap().remove(key);
    }
}

#[test]
fn recovery_splits_build_changes_even_without_a_start_or_clock_reset() {
    let mut value = recovery_rows(Some("111111111111"));
    value["records"].as_array_mut().unwrap().pop(); // Earlier application's unfinished match.
    let mut second = recovery_rows(Some("222222222222"));
    second["records"].as_array_mut().unwrap().remove(0); // Rotated-away start.
    for row in second["records"].as_array_mut().unwrap() {
        row["elapsed_ms"] = serde_json::json!(row["elapsed_ms"].as_u64().unwrap() + 1000);
    }
    value["records"]
        .as_array_mut()
        .unwrap()
        .extend(second["records"].as_array().unwrap().clone());
    let report = recover_with_revision(value, Some(revision("333333333333"))).unwrap();
    assert_eq!(report.runtime_revision, Some(revision("222222222222")));
    assert_eq!(report.package_revision, Some(revision("333333333333")));
    assert_eq!(report.events.len(), 2);
    assert_eq!(report.duration_ms, 10);
    assert!(report.started_in_progress);
    assert!(report.incomplete_log);
}
#[test]
fn recovery_is_bounded_deterministic_and_preserves_incomplete_status() {
    use crate::runtime_log::{Event as LogEvent, Record};
    let row = |phase, elapsed_ms, event| Record {
        schema: 1,
        runtime_revision: None,
        event,
        elapsed_ms,
        state: state(phase),
        dropped: 0,
    };
    let value = serde_json::json!({"records":[row(Phase::Loading, 10, LogEvent::Start), row(Phase::Playing, 20, LogEvent::State), row(Phase::PostGame, 30, LogEvent::State)]});
    let report = recover_recent(value.clone()).unwrap();
    // Captured from the pre-identity implementation, not computed by the new code.
    assert_eq!(report.id, "02dea9293ba7aa6ee26dcd4550863baf");
    assert!(report.recovered);
    assert_eq!(report.end, End::PostGame);
    assert_eq!(report.id, recover_recent(value).unwrap().id);
    assert_eq!(report.duration_ms, 20);
    let mut store = Store::default();
    store.enqueue(report.clone()).unwrap();
    upload(&mut store, 0, |_| Ok(()), &mut FakeApi::default()).unwrap();
    let restored: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    assert_eq!(restored.recovered_receipt, Some((report.id, 42)));
    let partial =
        recover_recent(serde_json::json!({"records":[row(Phase::Playing, 100, LogEvent::State)]}))
            .unwrap();
    assert_eq!(partial.end, End::RecoveredPartial);
    assert!(partial.started_in_progress);
    assert!(recover_recent(
        serde_json::json!({"records":[row(Phase::Lobby, 100, LogEvent::State)]})
    )
    .is_err());
    let mut corrupt = serde_json::to_value(row(Phase::Playing, 100, LogEvent::State)).unwrap();
    corrupt["account"] = "must-not-upload".into();
    assert!(recover_recent(serde_json::json!({"records":[corrupt]})).is_err());
}
#[test]
fn recovery_does_not_join_two_application_sessions() {
    use crate::runtime_log::{Event as LogEvent, Record};
    let row = |phase, elapsed_ms, event| Record {
        schema: 1,
        runtime_revision: None,
        event,
        elapsed_ms,
        state: state(phase),
        dropped: 0,
    };
    let value = serde_json::json!({"records":[row(Phase::Playing, 800, LogEvent::State),row(Phase::Lobby,0,LogEvent::Start),row(Phase::Loading,10,LogEvent::State),row(Phase::Playing,20,LogEvent::State),row(Phase::PostGame,40,LogEvent::State)]});
    let r = recover_recent(value).unwrap();
    assert_eq!(r.end, End::PostGame);
    assert!(!r.started_in_progress);
    assert_eq!(r.duration_ms, 30);
}
fn state(phase: Phase) -> Snapshot {
    let mut s = Snapshot::from_status(&Status::default());
    s.phase = phase;
    s.capture = Capture::Waiting;
    s.ocr = Ocr::Waiting;
    s
}

#[test]
fn recovered_idle_match_keeps_legacy_receipt_across_filter_and_capacity_changes() {
    use crate::runtime_log::{Event as LogEvent, Gate, Record, Stream};
    let rows: Vec<_> = (0..=100)
        .map(|i| {
            let mut s = state(match i {
                0 => Phase::Selection,
                100 => Phase::PostGame,
                _ => Phase::Playing,
            });
            s.stream = Stream::WaitingSelection;
            s.gate = if i % 2 == 0 {
                Gate::Saving
            } else {
                Gate::Pending
            };
            Record {
                schema: 1,
                runtime_revision: None,
                event: LogEvent::State,
                elapsed_ms: i * 120,
                state: s,
                dropped: 0,
            }
        })
        .collect();
    let report = recover_recent(serde_json::json!({"status":"ok", "records":rows})).unwrap();
    // Captured before the start classification, jitter filter and capacity changes.
    assert_eq!(report.id, "ed3c72e41e1eb78f98fbd34dac2eb8e2");
    assert!(!report.started_in_progress);
    assert!(!report.incomplete_log);
    assert_eq!(report.events.len(), 2);
    assert_eq!(report.dropped_events, 0);
}

#[test]
fn every_game_including_zero_analyses_uploads_once_and_disconnect_is_not_completion() {
    let mut t = Tracker::with_nonce(1);
    assert!(t.observe(state(Phase::Lobby), 0).is_none());
    assert!(t.observe(state(Phase::Loading), 1).is_none());
    assert!(t.observe(state(Phase::Playing), 2).is_none());
    assert!(t.observe(state(Phase::Unknown), 3).is_none());
    assert!(t.observe(state(Phase::Playing), 4).is_none());
    let first = t.observe(state(Phase::PostGame), 5).unwrap();
    assert_eq!(first.end, End::PostGame);
    assert_eq!(first.analysed, 0);
    assert!(t.observe(state(Phase::PostGame), 6).is_none());
    t.observe(state(Phase::Playing), 7);
    let second = t.observe(state(Phase::Lobby), 8).unwrap();
    assert_eq!(second.end, End::LeftMatch);
    assert!(!second.started_in_progress);
    assert_ne!(first.id, second.id);
}

#[test]
fn playing_without_loading_uses_pregame_evidence_and_initial_level() {
    for phase in [Phase::Unknown, Phase::Lobby, Phase::Selection] {
        for level in [None, Some(3), Some(4)] {
            let mut t = Tracker::with_nonce(1);
            t.observe(state(phase), 0);
            t.observe(state(Phase::Unknown), 1);
            let mut s = state(Phase::Playing);
            s.level = level;
            t.observe(s.clone(), 2);
            s.level = Some(10);
            t.observe(s, 3);
            let report = t.finish().unwrap();
            assert_eq!(
                report.started_in_progress,
                phase == Phase::Unknown || level == Some(4),
                "{phase:?} {level:?}"
            );
        }
    }
}

#[test]
fn idle_gate_and_black_frame_churn_keep_periodic_samples_and_real_changes() {
    use crate::runtime_log::{CaptureFallback, Gate, Stream};
    let mut t = Tracker::with_nonce(1);
    let mut s = state(Phase::Playing);
    s.stream = Stream::WaitingSelection;
    for i in 0..=500 {
        s.gate = [Gate::Saving, Gate::Pending, Gate::Fallback][i % 3];
        s.interval_ms = Some(if i % 3 == 0 { 1000 } else { 120 });
        s.capture_fallback = (i % 3 != 0).then_some(CaptureFallback::BlackFrame);
        t.observe(s.clone(), i as u64 * 120);
    }
    s.level = Some(4);
    t.observe(s.clone(), 60_120);
    s.overlay_prepared = true;
    t.observe(s.clone(), 60_240);
    s.gate = Gate::Saving;
    t.observe(s, 60_360);
    let r = t.observe(state(Phase::PostGame), 60_480).unwrap();
    assert_eq!(r.dropped_events, 0);
    assert_eq!(
        r.events.iter().map(|e| e.elapsed_ms).collect::<Vec<_>>(),
        [0, 30_000, 60_000, 60_120, 60_240, 60_360, 60_480]
    );
}

#[test]
fn retaining_flicker_preserves_diagnostics_faults_and_analysis_totals() {
    use crate::runtime_log::{Failure, Stream};
    use fuze_contract::wire::TitleRead::{Empty, LowConfidence};
    let mut t = Tracker::with_nonce(1);
    let mut s = state(Phase::Playing);
    s.stream = Stream::Retaining;
    for i in 0..=13 {
        s.analyses = i;
        s.title_reads = [if i % 2 == 0 { Empty } else { LowConfidence }; 3].into();
        s.analysis_ms = Some(if i == 5 { 42.0 } else { 1.0 });
        t.observe(s.clone(), i * 120);
    }
    s.picks = Some(Default::default());
    t.observe(s.clone(), 1600);
    s.combos = Some(crate::augment_combos::Diagnostics {
        data: crate::augment_combos::DataState::Ready,
        rows: 1,
        matched: 1,
        delivered: true,
    });
    t.observe(s.clone(), 1700);
    s.issue = Issue::Ocr;
    t.observe(s.clone(), 1800);
    s.failure = Failure::Worker;
    t.observe(s.clone(), 1900);
    s.ocr = Ocr::Failed;
    let r = t.observe(s, 2000).unwrap();
    assert_eq!(r.first_fault.unwrap().elapsed_ms, 2000);
    assert_eq!(r.analysed, 13);
    assert_eq!(r.peak_analysis_ms, Some(42.0));
    assert_eq!(
        r.events.iter().map(|e| e.elapsed_ms).collect::<Vec<_>>(),
        [0, 1560, 1600, 1700, 1800, 1900, 2000]
    );
}

#[test]
fn fault_is_immediate_and_final_report_updates_same_issue_after_restart() {
    let mut t = Tracker::with_nonce(2);
    let mut s = state(Phase::Playing);
    t.observe(s.clone(), 0);
    s.capture = Capture::Failed;
    let early = t.observe(s.clone(), 100).unwrap();
    assert!(t.observe(s, 200).is_none());
    let final_report = t.observe(state(Phase::PostGame), 300).unwrap();
    assert_eq!(early.id, final_report.id);
    let mut store = Store::default();
    store.enqueue(early).unwrap();
    store.entries[0].issue = Some(42);
    store.entries[0].sent = true;
    let bytes = serde_json::to_vec(&store).unwrap();
    let mut restored: Store = serde_json::from_slice(&bytes).unwrap();
    restored.enqueue(final_report).unwrap();
    assert_eq!(restored.entries.len(), 1);
    assert_eq!(restored.entries[0].issue, Some(42));
    assert!(!restored.entries[0].sent);
    assert_eq!(restored.entries[0].report.end, End::PostGame);
}
#[test]
fn partial_not_full_unknown_or_stat_shards_is_an_actionable_read_failure() {
    use fuze_contract::wire::TitleRead::*;
    let mut t = Tracker::with_nonce(3);
    let mut s = state(Phase::Playing);
    s.analyses = 1;
    s.title_reads = [Empty; 3].into();
    assert!(t.observe(s.clone(), 1).is_none());
    s.analyses = 2;
    s.title_reads = [StatShard; 3].into();
    assert!(t.observe(s.clone(), 2).is_none());
    s.analyses = 3;
    s.title_reads = [Exact, NoCatalog, LowConfidence].into();
    let r = t.observe(s, 3).unwrap();
    assert_eq!(r.partial_observations, 1);
}
#[test]
fn report_is_bounded_and_does_not_copy_free_form_status_or_account_data() {
    let mut status = Status::default();
    status.preferences.manual_directory = "C:\\private-name\\private-token".into();
    status.ui_locale = "private-name".into();
    status.pipeline.error = Some("private-token");
    status.pipeline.picked = std::sync::Arc::new(vec![(1234, "private-name".into())]);
    status.pipeline.pick_diagnostics = Some(crate::augment_picks::Diagnostics {
        owned: 1,
        ..Default::default()
    });
    let mut s = Snapshot::from_status(&status);
    s.phase = Phase::Playing;
    let mut t = Tracker::with_nonce(4);
    for n in 0..300 {
        s.analyses = n;
        s.analysis_ms = Some(12.);
        t.observe(s.clone(), n * 30_000);
    }
    let report = t.finish().unwrap();
    assert_eq!(report.events.len(), MAX_EVENTS);
    let payload = String::from_utf8(report.payload().unwrap()).unwrap();
    assert!(!payload.contains("private-name"));
    assert!(!payload.contains("private-token"));
    assert!(!payload.contains("manual_directory"));
    assert!(payload.len() <= 60 * 1024);
    let mut invalid = serde_json::to_value(&report).unwrap();
    invalid["token"] = "private-token".into();
    assert!(serde_json::from_value::<Report>(invalid).is_err());
}
#[test]
fn outbox_capacity_and_interrupted_match_never_silently_become_confirmed_postgame() {
    let mut t = Tracker::with_nonce(5);
    let mut store = Store::default();
    for n in 0..MAX_QUEUE {
        t.observe(state(Phase::Playing), n as u64 * 10);
        store.enqueue(t.finish().unwrap()).unwrap();
    }
    assert!(store
        .entries
        .iter()
        .all(|e| e.report.end == End::AppStopped));
    t.observe(state(Phase::Playing), 400);
    assert_eq!(
        store.enqueue(t.finish().unwrap()),
        Err("feedback-queue-full")
    );
}
#[derive(Default)]
struct FakeApi {
    calls: Vec<Option<u64>>,
    found: Option<u64>,
    fail: Option<&'static str>,
}
impl Api for FakeApi {
    fn lookup(&mut self, _: &str, _: &str) -> Result<Option<u64>> {
        Ok(self.found)
    }
    fn send(&mut self, number: Option<u64>, payload: &[u8]) -> Result<u64> {
        let value: serde_json::Value = serde_json::from_slice(payload).unwrap();
        assert!(value["body"].as_str().unwrap().contains("实际领取轮次未知"));
        self.calls.push(number);
        if let Some(e) = self.fail {
            Err(e)
        } else {
            Ok(number.unwrap_or(42))
        }
    }
}
#[test]
fn whole_report_flow_creates_then_patches_and_uncertain_post_never_creates_twice() {
    let mut tracker = Tracker::with_nonce(6);
    let mut s = state(Phase::Playing);
    tracker.observe(s.clone(), 0);
    s.capture = Capture::Failed;
    let early = tracker.observe(s, 1).unwrap();
    let final_report = tracker.observe(state(Phase::PostGame), 2).unwrap();
    let mut store = Store::default();
    store.enqueue(early).unwrap();
    let mut api = FakeApi {
        fail: Some("feedback-network"),
        ..Default::default()
    };
    let saves = std::cell::RefCell::new(Vec::new());
    let save = |store: &Store| {
        saves.borrow_mut().push(serde_json::to_vec(store).unwrap());
        Ok(())
    };
    assert_eq!(
        upload(&mut store, 0, save, &mut api),
        Err("feedback-network")
    );
    assert!(store.entries[0].uncertain);
    // Simulate process restart after GitHub accepted a POST but its response was lost.
    store = serde_json::from_slice(saves.borrow().last().unwrap()).unwrap();
    api.fail = None;
    assert_eq!(
        upload(&mut store, 0, |_| Ok(()), &mut api),
        Err("feedback-uncertain")
    );
    assert_eq!(api.calls, vec![None]);
    api.found = Some(42);
    upload(&mut store, 0, |_| Ok(()), &mut api).unwrap();
    store.enqueue(final_report).unwrap();
    upload(&mut store, 0, |_| Ok(()), &mut api).unwrap();
    assert_eq!(api.calls, vec![None, Some(42), Some(42)]);
    assert!(store.entries.is_empty());
    assert_eq!(store.latest_issue, Some(42));
}
#[test]
fn refused_or_unsent_requests_can_retry_and_unwritable_queue_never_posts() {
    let mut t = Tracker::with_nonce(7);
    t.observe(state(Phase::Playing), 0);
    let r = t.finish().unwrap();
    let mut store = Store::default();
    store.enqueue(r).unwrap();
    let mut api = FakeApi::default();
    assert_eq!(
        upload(&mut store, 0, |_| Err("feedback-store"), &mut api),
        Err("feedback-store")
    );
    assert!(api.calls.is_empty());
    assert!(!store.entries[0].uncertain);
    api.fail = Some("feedback-not-sent");
    assert_eq!(
        upload(&mut store, 0, |_| Ok(()), &mut api),
        Err("feedback-not-sent")
    );
    assert!(!store.entries[0].uncertain);
    api.fail = None;
    upload(&mut store, 0, |_| Ok(()), &mut api).unwrap();
    assert!(store.entries.is_empty());
}
#[test]
fn counters_are_per_observed_match_not_cumulative_host_lifetime() {
    let mut t = Tracker::with_nonce(8);
    let mut s = state(Phase::Loading);
    s.analyses = 200;
    t.observe(s.clone(), 0);
    s.phase = Phase::Playing;
    s.analyses = 203;
    t.observe(s.clone(), 1);
    s.phase = Phase::PostGame;
    assert_eq!(t.observe(s.clone(), 2).unwrap().analysed, 3);
    s.phase = Phase::Loading;
    t.observe(s.clone(), 3);
    s.phase = Phase::Playing;
    s.analyses = 205;
    t.observe(s, 4);
    assert_eq!(t.finish().unwrap().analysed, 2);
}
#[test]
fn persistent_outbox_is_exclusive_and_corrupt_existing_data_is_preserved() {
    let parent = std::env::temp_dir();
    let dir = parent.join(format!(
        "fuze-feedback-fixture-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let path = dir.join("github-feedback-v1.json");
    let guard = lock(&path).unwrap();
    assert!(lock(&path).is_err());
    let mut tracker = Tracker::with_nonce(9);
    tracker.observe(state(Phase::Playing), 0);
    let mut store = Store::default();
    store.enabled = true;
    store.enqueue(tracker.finish().unwrap()).unwrap();
    store.save(&path).unwrap();
    let restored = Store::load(&path).unwrap();
    assert!(restored.enabled);
    assert_eq!(restored.entries.len(), 1);
    drop(guard);
    // Final UI-held report is passed in the stop command, before any credential
    // lookup/network work. Shutdown must persist it even with network cancelled.
    tracker.observe(state(Phase::Playing), 10);
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(Command::Stop(vec![tracker.finish().unwrap()]))
        .unwrap();
    worker(
        path.clone(),
        rx,
        Arc::new(Mutex::new(View::default())),
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    );
    assert_eq!(Store::load(&path).unwrap().entries.len(), 2);
    let guard = lock(&path).unwrap();
    std::fs::write(&path, b"not-a-report").unwrap();
    assert!(Store::load(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"not-a-report");
    drop(guard);
    assert_eq!(dir.parent(), Some(parent.as_path()));
    assert!(dir
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("fuze-feedback-fixture-"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn combo_transitions_survive_idle_tail_and_legacy_fields_remain_optional() {
    use crate::{
        augment_combos::{DataState, Diagnostics as Combos},
        augment_picks::Diagnostics as Picks,
    };
    let mut s = state(Phase::Playing);
    let legacy = serde_json::to_value(&s).unwrap();
    assert!(legacy.get("picks").is_none() && legacy.get("combos").is_none());
    assert!(serde_json::from_value::<Snapshot>(legacy)
        .unwrap()
        .picks
        .is_none());
    let mut t = Tracker::with_nonce(12);
    s.picks = Some(Picks::default());
    t.observe(s.clone(), 0);
    s.picks.as_mut().unwrap().owned = 1;
    s.picks.as_mut().unwrap().clicks = 1;
    s.combos = Some(Combos {
        data: DataState::Ready,
        rows: 10,
        matched: 1,
        delivered: true,
    });
    t.observe(s.clone(), 1000);
    s.combos.as_mut().unwrap().matched = 0;
    s.combos.as_mut().unwrap().delivered = false;
    for n in 1..200 {
        t.observe(s.clone(), 1000 + n * 30_000);
    }
    let report = t.finish().unwrap();
    assert_eq!(report.events.len(), MAX_EVENTS);
    assert!(report
        .events
        .iter()
        .any(|e| e.state.combos.is_some_and(|c| c.delivered)));
    let payload = String::from_utf8(report.payload().unwrap()).unwrap();
    assert!(payload.contains("delivered"));
    assert!(!payload.contains("important"));
    assert!(payload.len() <= 60 * 1024);
    let mut invalid = serde_json::to_value(&s).unwrap();
    invalid["picks"]["reason"] = "private-arbitrary-string".into();
    assert!(serde_json::from_value::<Snapshot>(invalid).is_err());
}

#[test]
fn legacy_long_reports_keep_fifo_recovery_layout() {
    let mut t = Tracker::with_nonce(17);
    let mut s = state(Phase::Playing);
    for n in 0..100 {
        s.capture = if n % 2 == 0 {
            Capture::Failed
        } else {
            Capture::Waiting
        };
        t.observe(s.clone(), n * 30_000);
    }
    let r = t.finish().unwrap();
    assert_eq!(
        r.events.front().unwrap().elapsed_ms,
        (100 - MAX_EVENTS as u64) * 30_000
    );
    assert!(r.events.iter().all(|e| !e.important));
}

#[test]
fn dense_post_game_report_compacts_json_instead_of_exceeding_60kb_and_clogging_queue() {
    use crate::augment_combos::{DataState, Diagnostics as Combos};
    use crate::augment_picks::{Diagnostics as Picks, Reason as PickReason};
    use crate::runtime_log::{CaptureFallback, CaptureSource, Gate, WorkerFailure};
    use fuze_contract::wire::TitleRead;
    let mut t = Tracker::with_revision(99, Some(revision("4856b5cc3475")));
    let mut s = state(Phase::Playing);
    s.capture_source = Some(CaptureSource::ScreenBitmap);
    s.capture_fallback = Some(CaptureFallback::BlackFrame);
    s.gate = Gate::Selection;
    s.interval_ms = Some(120);
    s.level = Some(15);
    s.readable_slots = Some([true, true, false].into());
    s.worker_failure = Some(WorkerFailure::RecoveredUseNextFrame);
    s.worker_cause = Some(WorkerFailure::InferenceExecution);
    s.title_reads = [TitleRead::Exact, TitleRead::Fuzzy, TitleRead::NoCatalog].into();
    s.analysis_ms = Some(42.5);
    s.process_cpu_percent = Some(12.3);
    s.process_memory_mb = Some(218.7);
    s.picks = Some(Picks {
        owned: 3,
        clicks: 4,
        cancelled: 1,
        reason: PickReason::HudTimeout,
        observer_failed: false,
    });
    s.combos = Some(Combos {
        data: DataState::Ready,
        rows: 128,
        matched: 3,
        delivered: true,
    });
    for n in 0..MAX_EVENTS as u64 {
        s.analyses = n + 1;
        s.ocr = if n % 2 == 0 {
            Ocr::Directml
        } else {
            Ocr::Failed
        };
        t.observe(s.clone(), n * 1_000);
    }
    s.phase = Phase::PostGame;
    let report = t.observe(s, MAX_EVENTS as u64 * 1_000).unwrap();
    assert_eq!(report.events.len(), MAX_EVENTS);
    assert!(report.first_fault.is_some());
    // Pretty-printed JSON for a fully populated buffer exceeds 60 KB.
    let pretty_len = report.encode_payload(true).unwrap().len();
    assert!(
        pretty_len > MAX_PAYLOAD_BYTES,
        "expected pretty payload > 60KB, got {pretty_len}"
    );
    // Compact JSON preserves the full buffer with room for larger field values.
    let bytes = report.payload().unwrap();
    assert!(bytes.len() <= MAX_PAYLOAD_BYTES - 4 * 1024);
    let outer: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let body = outer["body"].as_str().unwrap();
    let json_block = body
        .split("```json\n")
        .nth(1)
        .unwrap()
        .split("\n```")
        .next()
        .unwrap();
    let decoded: Report = serde_json::from_str(json_block).unwrap();
    assert_eq!(decoded.events.len(), MAX_EVENTS);
    assert!(decoded.first_fault.is_some());

    // Queue upload succeeds cleanly and drains the completed post-game entry.
    let mut store = Store::default();
    store.enqueue(report.clone()).unwrap();
    let mut api = FakeApi::default();
    upload(&mut store, 0, |_| Ok(()), &mut api).unwrap();
    assert!(store.entries.is_empty());

    // Under a tight simulated budget, progressive trimming drops oldest non-important events
    // while keeping first_fault and the terminal PostGame event.
    let trimmed_bytes = report.payload_within(6 * 1024).unwrap();
    assert!(trimmed_bytes.len() <= 6 * 1024);
    let trimmed_outer: serde_json::Value = serde_json::from_slice(&trimmed_bytes).unwrap();
    let trimmed_block = trimmed_outer["body"]
        .as_str()
        .unwrap()
        .split("```json\n")
        .nth(1)
        .unwrap()
        .split("\n```")
        .next()
        .unwrap();
    let trimmed: Report = serde_json::from_str(trimmed_block).unwrap();
    assert!(trimmed.incomplete_log);
    assert!(trimmed.dropped_events > 0);
    assert!(trimmed.first_fault.is_some());
    assert_eq!(trimmed.events.back().unwrap().state.phase, Phase::PostGame);
}
