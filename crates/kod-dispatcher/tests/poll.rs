mod common;

use common::*;
use kod_dispatcher::Polled;
use kod_tracker::{Delivery, TaskEvent};
use std::sync::atomic::Ordering;

fn labelled(id: &str, issue: &str) -> Delivery {
    Delivery {
        id: id.into(),
        event: TaskEvent::Labeled {
            issue: issue.into(),
            by: "dev".into(),
        },
    }
}

fn work(h: &Harness) {
    while h.d.work_once().unwrap() {}
}

#[test]
fn polled_events_start_runs_like_webhooks_and_never_twice() {
    let h = harness();
    // Recorded before the first poll: where Kod starts, not replayed.
    h.tracker.record_event(labelled("event:1", "FAKE-2"));
    assert_eq!(h.d.poll().unwrap(), Polled::default());
    h.tracker.record_event(labelled("event:2", "FAKE-1"));
    assert_eq!(
        h.d.poll().unwrap(),
        Polled {
            queued: 1,
            duplicates: 0
        }
    );
    work(&h);
    assert_eq!(h.gw.calls(), ["start run-1 FAKE-1 acme/app"]);
    assert_eq!(h.d.poll().unwrap(), Polled::default());
    // The same event read again (a crash before the cursor was kept, or the
    // tracker's window edge) is a duplicate, also after a restart.
    h.sql("UPDATE poll_cursor SET cursor = '1'");
    let again = h.reopen();
    assert_eq!(
        again.poll().unwrap(),
        Polled {
            queued: 0,
            duplicates: 1
        }
    );
    while again.work_once().unwrap() {}
    // A restart stops the run it found running; nothing starts a second one.
    assert_eq!(h.gw.calls(), ["start run-1 FAKE-1 acme/app", "stop run-1"]);
    assert_eq!(h.states().len(), 1);
}

#[test]
fn a_failed_poll_keeps_the_cursor_and_the_next_poll_reads_the_events() {
    let h = harness();
    h.d.poll().unwrap();
    h.tracker.record_event(labelled("event:1", "FAKE-1"));
    h.flaky.fail_writes.store(true, Ordering::SeqCst);
    assert!(h.d.poll().is_err());
    assert_eq!(h.count("SELECT count(*) FROM deliveries"), 0);
    h.flaky.fail_writes.store(false, Ordering::SeqCst);
    assert_eq!(h.d.poll().unwrap().queued, 1);
    work(&h);
    assert_eq!(h.states(), [("run-1".to_owned(), "running")]);
}

#[test]
fn a_polled_label_removal_cancels_the_run() {
    let h = harness();
    h.d.poll().unwrap();
    h.tracker.record_event(labelled("event:1", "FAKE-1"));
    h.d.poll().unwrap();
    work(&h);
    h.tracker.record_event(Delivery {
        id: "event:2".into(),
        event: TaskEvent::Unlabeled {
            issue: "FAKE-1".into(),
            by: "dev".into(),
        },
    });
    h.d.poll().unwrap();
    work(&h);
    assert_eq!(h.states(), [("run-1".to_owned(), "canceled")]);
}
