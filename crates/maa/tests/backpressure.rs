//! Backpressure replay: a fake core callback thread floods a bounded queue
//! while the consumer stays away, then drains it.
//!
//! The queue must sacrifice only sub-task messages, keep every task-chain and
//! completion message in callback order, and finish with an `Overflow` count.

use std::thread;
use std::time::Duration;

use maa::EventKind;
use maa::events::{CoreEvent, event_bus};

const PHASES: usize = 6;
const SUBTASKS_PER_PHASE: usize = 20;

fn task(what: &str) -> CoreEvent {
    CoreEvent::from_message(10001, &format!(r#"{{"what":"{what}"}}"#))
}

fn subtask(what: &str) -> CoreEvent {
    CoreEvent::from_message(20001, &format!(r#"{{"what":"{what}"}}"#))
}

#[test]
fn a_slow_consumer_loses_only_sub_tasks_and_sees_the_overflow_count() {
    // Small capacity so the replay reliably overflows.
    let (sender, receiver) = event_bus(8);

    // This thread stands in for MaaCore's callback thread replaying a task.
    let producer = thread::spawn(move || {
        for phase in 0..PHASES {
            sender.send(task(&format!("phase-{phase}")));
            for subtask_index in 0..SUBTASKS_PER_PHASE {
                sender.send(subtask(&format!("sub-{phase}-{subtask_index}")));
            }
        }
        sender.send(CoreEvent::from_message(
            3,
            r#"{"what":"AllTasksCompleted"}"#,
        ));
        sender
    });

    // The slow consumer: do not drain while the burst is arriving.
    thread::sleep(Duration::from_millis(50));
    let sender = producer.join().expect("callback replay");
    sender.close();

    let mut tasks = Vec::new();
    let mut kept_subtasks = 0usize;
    let mut completed = false;
    let mut overflow = None;

    while let Some(event) = receiver.recv() {
        match event.kind {
            EventKind::TaskChain => tasks.push(event.what),
            EventKind::SubTask => kept_subtasks += 1,
            EventKind::AllTasksCompleted => completed = true,
            EventKind::Overflow => overflow = Some(event.dropped),
            _ => panic!("unexpected event: {event:?}"),
        }
    }

    // Every task-chain event survived, in the order the core emitted it.
    let expected: Vec<String> = (0..PHASES).map(|phase| format!("phase-{phase}")).collect();
    assert_eq!(tasks, expected);

    assert!(completed, "AllTasksCompleted must never be dropped");
    assert!(
        kept_subtasks < PHASES * SUBTASKS_PER_PHASE,
        "the replay must actually overflow"
    );

    // The last event reports exactly how many sub-task messages were lost.
    let dropped = overflow.expect("an Overflow event must close the stream");
    assert_eq!(
        dropped as usize,
        PHASES * SUBTASKS_PER_PHASE - kept_subtasks
    );
    println!(
        "backpressure replay: kept {} sub-tasks, Overflow reports {} dropped",
        kept_subtasks, dropped
    );
}
