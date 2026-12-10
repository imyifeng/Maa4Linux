//! Core callback messages: classification, bounded delivery and rendering.
//!
//! MaaCore invokes the callback on its own thread, once per message. The
//! callback must never block the core, so it writes into a bounded queue.
//! When the queue is full only the oldest `SubTask` messages are dropped;
//! task-chain, connection, completion and unknown messages are always kept.
//! Once the consumer has caught up, an [`EventKind::Overflow`] event reports
//! how many sub-task messages were lost.
//!
//! The queue is ordered exactly like the core callback sequence, so the
//! event stream is a faithful (if lossy for sub-tasks) transcript of the run.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::{RecvTimeoutError, TryRecvError};
use serde_json::{Map, Value, json};

/// Default backlog between the core callback thread and its consumer.
pub const DEFAULT_EVENT_CAPACITY: usize = 1024;

/// MaaCore's `AsstMsg::ConnectionInfo` id.
const CONNECTION_INFO: i32 = 2;
/// MaaCore's `AsstMsg::AllTasksCompleted` id.
const ALL_TASKS_COMPLETED: i32 = 3;
/// First message id of the task-chain range; denotes a failed chain.
pub(crate) const TASK_CHAIN_ERROR: i32 = 10000;
/// `TaskChainStopped`, emitted for an explicit stop.
pub(crate) const TASK_CHAIN_STOPPED: i32 = 10004;
/// First message id of the sub-task range; denotes a failed sub-task.
pub(crate) const SUB_TASK_ERROR: i32 = 20000;
/// `TaskChainError` ..= `TaskChainStopped`.
const TASK_CHAIN_IDS: std::ops::RangeInclusive<i32> = 10000..=10004;
/// `SubTaskError` ..= `SubTaskStopped`.
const SUB_TASK_IDS: std::ops::RangeInclusive<i32> = 20000..=20004;

/// The six event categories exposed to the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    TaskChain,
    SubTask,
    Connection,
    AllTasksCompleted,
    Overflow,
    Unknown,
}

impl EventKind {
    /// Stable name used in human and JSON output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TaskChain => "TaskChain",
            Self::SubTask => "SubTask",
            Self::Connection => "Connection",
            Self::AllTasksCompleted => "AllTasksCompleted",
            Self::Overflow => "Overflow",
            Self::Unknown => "Unknown",
        }
    }

    fn from_msg_id(msg_id: i32) -> Self {
        match msg_id {
            CONNECTION_INFO => Self::Connection,
            ALL_TASKS_COMPLETED => Self::AllTasksCompleted,
            id if TASK_CHAIN_IDS.contains(&id) => Self::TaskChain,
            id if SUB_TASK_IDS.contains(&id) => Self::SubTask,
            _ => Self::Unknown,
        }
    }

    /// MaaCore message id mapped to the action it represents.
    fn action_name(msg_id: i32) -> Option<&'static str> {
        match msg_id {
            10000 => Some("TaskChainError"),
            10001 => Some("TaskChainStart"),
            10002 => Some("TaskChainCompleted"),
            10003 => Some("TaskChainExtraInfo"),
            10004 => Some("TaskChainStopped"),
            20000 => Some("SubTaskError"),
            20001 => Some("SubTaskStart"),
            20002 => Some("SubTaskCompleted"),
            20003 => Some("SubTaskExtraInfo"),
            20004 => Some("SubTaskStopped"),
            _ => None,
        }
    }

    /// Whether the queue may drop this kind under backpressure.
    const fn is_droppable(self) -> bool {
        matches!(self, Self::SubTask)
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One callback message, classified without rewriting its payload.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreEvent {
    pub kind: EventKind,
    /// `AsstMsgId` exactly as MaaCore sent it.
    pub msg_id: i32,
    /// The raw `what` string; never interpreted, so unknown values survive.
    pub what: String,
    /// The raw `why` string when the message carries one.
    pub why: String,
    /// The raw `details` object (or `null` when absent).
    pub details: Value,
    /// Full decoded message, used to read uuid/resolution and kept for
    /// unknown messages.
    pub(crate) raw: Value,
    /// Number of sub-task messages dropped since the previous overflow.
    pub dropped: u64,
}

impl CoreEvent {
    /// Decode one MaaCore callback. Malformed JSON is preserved as a string
    /// instead of being discarded.
    pub fn from_message(msg_id: i32, text: &str) -> Self {
        let raw =
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_owned()));
        let string = |name: &str| {
            raw.get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let details = raw.get("details").cloned().unwrap_or(Value::Null);

        Self {
            kind: EventKind::from_msg_id(msg_id),
            msg_id,
            what: string("what"),
            why: string("why"),
            details,
            raw,
            dropped: 0,
        }
    }

    fn overflow(dropped: u64) -> Self {
        Self {
            kind: EventKind::Overflow,
            msg_id: 0,
            what: EventKind::Overflow.as_str().to_owned(),
            why: String::new(),
            details: Value::Null,
            raw: Value::Null,
            dropped,
        }
    }

    /// JSON value printed by `--json`; always contains `kind` and `what`.
    pub fn json(&self) -> Value {
        let mut object = Map::new();
        object.insert("kind".to_owned(), json!(self.kind.as_str()));
        object.insert("what".to_owned(), json!(self.what));

        if self.kind == EventKind::Overflow {
            object.insert("dropped".to_owned(), json!(self.dropped));
            return Value::Object(object);
        }

        object.insert("msg_id".to_owned(), json!(self.msg_id));
        object.insert("details".to_owned(), self.details.clone());
        // `taskchain`/`subtask`/`taskid` live at the top level in MaaCore's
        // payload; surface them so `--json` consumers do not need `raw`.
        for key in ["taskchain", "subtask", "taskid"] {
            if let Some(value) = self.raw.get(key) {
                object.insert(key.to_owned(), value.clone());
            }
        }
        if !self.why.is_empty() {
            object.insert("why".to_owned(), json!(self.why));
        }
        if self.kind == EventKind::Unknown {
            object.insert("raw".to_owned(), self.raw.clone());
        }

        Value::Object(object)
    }

    /// One line of `--json` output. `serde_json` guarantees it stays on one
    /// line and can be parsed by `jq -c .`.
    pub fn json_line(&self) -> String {
        self.json().to_string()
    }

    /// Human-readable one-line rendering.
    pub fn human_line(&self) -> String {
        if self.kind == EventKind::Overflow {
            return format!(
                "[Overflow] dropped {} sub-task event{}",
                self.dropped,
                if self.dropped == 1 { "" } else { "s" }
            );
        }

        let what = if self.what.is_empty() {
            // MaaCore sends no `what` for task-chain and sub-task messages;
            // the payload names the chain and the resource task instead.
            match self.kind {
                EventKind::TaskChain => self
                    .raw
                    .get("taskchain")
                    .and_then(Value::as_str)
                    .unwrap_or("(unknown task)"),
                EventKind::SubTask => self
                    .details
                    .get("task")
                    .and_then(Value::as_str)
                    .or_else(|| self.raw.get("subtask").and_then(Value::as_str))
                    .unwrap_or("(unknown subtask)"),
                _ => "(no what)",
            }
        } else {
            self.what.as_str()
        };
        let mut line = format!("[{}] {what}", self.kind);

        if self.what.is_empty()
            && let Some(action) = EventKind::action_name(self.msg_id)
        {
            line.push_str(&format!(" ({action})"));
        }

        if !self.why.is_empty() {
            line.push_str(&format!(" ({})", self.why));
        }
        if self.kind == EventKind::Unknown && !self.details.is_null() {
            line.push_str(&format!(" msg_id={} details={}", self.msg_id, self.details));
        }

        line
    }
}

/// Shared state of the callback-to-consumer queue.
struct BusState {
    queue: VecDeque<CoreEvent>,
    capacity: usize,
    dropped: u64,
    closed: bool,
}

struct EventBus {
    state: Mutex<BusState>,
    ready: Condvar,
}

impl EventBus {
    fn new(capacity: usize) -> Arc<Self> {
        assert!(capacity > 0, "the event queue needs room for one event");
        Arc::new(Self {
            state: Mutex::new(BusState {
                queue: VecDeque::with_capacity(capacity),
                capacity,
                dropped: 0,
                closed: false,
            }),
            ready: Condvar::new(),
        })
    }

    fn push(&self, event: CoreEvent) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if state.closed {
            return;
        }

        if state.queue.len() >= state.capacity {
            // Make room by sacrificing the oldest sub-task, wherever it sits
            // in the queue. Task-chain and connection ordering is preserved.
            if let Some(index) = state
                .queue
                .iter()
                .position(|queued| queued.kind.is_droppable())
            {
                state.queue.remove(index);
                state.dropped += 1;
            } else if event.kind.is_droppable() {
                // The queue is full of events that must never be dropped;
                // discard the incoming sub-task instead of blocking the core.
                state.dropped += 1;
                return;
            }
            // Non-droppable events are allowed to grow the queue beyond its
            // nominal capacity rather than be lost.
        }

        state.queue.push_back(event);
        self.ready.notify_one();
    }

    fn pop(&self, state: &mut BusState) -> Option<CoreEvent> {
        if let Some(event) = state.queue.pop_front() {
            return Some(event);
        }

        // The queue has fully recovered; report what was lost since the last
        // overflow before going back to waiting.
        if state.dropped > 0 {
            let dropped = std::mem::take(&mut state.dropped);
            return Some(CoreEvent::overflow(dropped));
        }

        None
    }

    fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
        self.ready.notify_all();
    }
}

/// Cloneable producer handed to the core callback.
#[derive(Clone)]
pub struct EventSender {
    bus: Arc<EventBus>,
}

impl EventSender {
    /// Enqueue without ever blocking the callback thread.
    pub fn send(&self, event: CoreEvent) {
        self.bus.push(event);
    }

    /// Wake blocked receivers; no further events are accepted.
    pub fn close(&self) {
        self.bus.close();
    }
}

/// Consumer of the core callback stream.
pub struct EventReceiver {
    bus: Arc<EventBus>,
}

impl EventReceiver {
    /// Block until the next event (including a synthetic overflow).
    pub fn recv(&self) -> Option<CoreEvent> {
        let mut state = self
            .bus
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        loop {
            if let Some(event) = self.bus.pop(&mut state) {
                return Some(event);
            }
            if state.closed {
                return None;
            }
            state = self
                .bus
                .ready
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Block up to `timeout` for the next event.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<CoreEvent, RecvTimeoutError> {
        let deadline = std::time::Instant::now() + timeout;
        let mut state = self
            .bus
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        loop {
            if let Some(event) = self.bus.pop(&mut state) {
                return Ok(event);
            }
            if state.closed {
                return Err(RecvTimeoutError::Disconnected);
            }

            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }

            let (next, timed_out) = self
                .bus
                .ready
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
            if timed_out.timed_out() {
                return Err(RecvTimeoutError::Timeout);
            }
        }
    }

    /// Take one event if one is ready.
    pub fn try_recv(&self) -> Result<CoreEvent, TryRecvError> {
        let mut state = self
            .bus
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(event) = self.bus.pop(&mut state) {
            Ok(event)
        } else if state.closed {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }
}

/// Create a bounded callback queue and its two endpoints.
pub fn event_bus(capacity: usize) -> (EventSender, EventReceiver) {
    let bus = EventBus::new(capacity);
    (
        EventSender {
            bus: Arc::clone(&bus),
        },
        EventReceiver { bus },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(what: &str) -> CoreEvent {
        CoreEvent::from_message(
            10001,
            &json!({"what": what, "details": {"task": what}}).to_string(),
        )
    }

    fn subtask(what: &str) -> CoreEvent {
        CoreEvent::from_message(
            20001,
            &json!({"what": what, "details": {"name": what}}).to_string(),
        )
    }

    fn drain(receiver: &EventReceiver) -> Vec<CoreEvent> {
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        events
    }

    #[test]
    fn classifies_every_message_id_range() {
        assert_eq!(CoreEvent::from_message(2, "{}").kind, EventKind::Connection);
        assert_eq!(
            CoreEvent::from_message(3, "{}").kind,
            EventKind::AllTasksCompleted
        );
        assert_eq!(
            CoreEvent::from_message(10000, "{}").kind,
            EventKind::TaskChain
        );
        assert_eq!(
            CoreEvent::from_message(10004, "{}").kind,
            EventKind::TaskChain
        );
        assert_eq!(
            CoreEvent::from_message(20000, "{}").kind,
            EventKind::SubTask
        );
        assert_eq!(
            CoreEvent::from_message(20004, "{}").kind,
            EventKind::SubTask
        );
        assert_eq!(CoreEvent::from_message(9999, "{}").kind, EventKind::Unknown);
        assert_eq!(
            CoreEvent::from_message(30000, "{}").kind,
            EventKind::Unknown
        );
    }

    #[test]
    fn chain_and_subtask_messages_name_the_payload_target() {
        let chain = CoreEvent::from_message(10000, r#"{"taskchain":"Fight","taskid":1}"#);
        assert_eq!(chain.human_line(), "[TaskChain] Fight (TaskChainError)");
        let json: Value = serde_json::from_str(&chain.json_line()).expect("valid JSON line");
        assert_eq!(json["taskchain"], "Fight");
        assert_eq!(json["taskid"], 1);

        let subtask = CoreEvent::from_message(
            20001,
            r#"{"taskchain":"Fight","subtask":"ProcessTask","details":{"task":"StageBegin"}}"#,
        );
        assert_eq!(subtask.human_line(), "[SubTask] StageBegin (SubTaskStart)");
        let json: Value = serde_json::from_str(&subtask.json_line()).expect("valid JSON line");
        assert_eq!(json["subtask"], "ProcessTask");
    }

    #[test]
    fn unknown_messages_keep_their_id_and_details() {
        let text = r#"{"what":"BrandNewThing","why":"because","details":{"field":[1,2,3],"nested":{"x":true}}}"#;
        let event = CoreEvent::from_message(4242, text);

        assert_eq!(event.kind, EventKind::Unknown);
        assert_eq!(event.msg_id, 4242);
        assert_eq!(event.what, "BrandNewThing");
        assert_eq!(event.why, "because");

        let json: Value = serde_json::from_str(&event.json_line()).expect("valid JSON line");
        assert_eq!(json["kind"], "Unknown");
        assert_eq!(json["what"], "BrandNewThing");
        assert_eq!(json["msg_id"], 4242);
        assert_eq!(json["details"]["field"], json!([1, 2, 3]));
        assert_eq!(json["details"]["nested"]["x"], true);
        assert_eq!(json["raw"]["details"]["field"], json!([1, 2, 3]));

        assert!(event.human_line().contains("msg_id=4242"));
    }

    #[test]
    fn malformed_json_is_preserved_as_unknown() {
        let event = CoreEvent::from_message(9999, "not json at all");
        assert_eq!(event.kind, EventKind::Unknown);
        assert_eq!(event.what, "");
        assert_eq!(event.raw, json!("not json at all"));
        assert_eq!(
            serde_json::from_str::<Value>(&event.json_line()).expect("valid JSON line")["raw"],
            "not json at all"
        );
    }

    #[test]
    fn json_lines_are_single_parseable_objects_with_kind_and_what() {
        for event in [
            task("StartUp"),
            subtask("Stage"),
            CoreEvent::from_message(2, r#"{"what":"Connected"}"#),
            CoreEvent::from_message(3, r#"{"what":"AllTasksCompleted"}"#),
            CoreEvent::from_message(9999, r#"{"what":"?"}"#),
            CoreEvent::overflow(7),
        ] {
            let line = event.json_line();
            assert!(!line.contains('\n'), "line must stay on one line: {line}");
            let value: Value = serde_json::from_str(&line).expect("valid JSON line");
            assert_eq!(value["kind"], event.kind.as_str());
            assert_eq!(value["what"], event.what);
        }
    }

    #[test]
    fn overflow_json_carries_the_dropped_count() {
        let value: Value =
            serde_json::from_str(&CoreEvent::overflow(12).json_line()).expect("valid JSON line");
        assert_eq!(value["kind"], "Overflow");
        assert_eq!(value["what"], "Overflow");
        assert_eq!(value["dropped"], 12);
        assert!(
            CoreEvent::overflow(1)
                .human_line()
                .contains("1 sub-task event")
        );
    }

    #[test]
    fn the_queue_drops_only_the_oldest_sub_tasks() {
        let (sender, receiver) = event_bus(4);

        sender.send(task("chain-1"));
        sender.send(subtask("sub-1"));
        sender.send(task("chain-2"));
        sender.send(subtask("sub-2")); // queue full
        sender.send(task("chain-3")); // drops sub-1
        sender.send(subtask("sub-3")); // drops sub-2
        sender.send(subtask("sub-4")); // drops sub-3

        let events = drain(&receiver);
        let kinds: Vec<_> = events.iter().map(|event| event.kind).collect();
        let whats: Vec<_> = events.iter().map(|event| event.what.as_str()).collect();

        assert_eq!(
            whats,
            ["chain-1", "chain-2", "chain-3", "sub-4", "Overflow"]
        );
        assert_eq!(
            kinds,
            [
                EventKind::TaskChain,
                EventKind::TaskChain,
                EventKind::TaskChain,
                EventKind::SubTask,
                EventKind::Overflow,
            ]
        );
        assert_eq!(events.last().expect("overflow").dropped, 3);
    }

    #[test]
    fn connection_and_completion_events_are_never_dropped() {
        let (sender, receiver) = event_bus(1);
        sender.send(subtask("sub-1"));
        sender.send(CoreEvent::from_message(2, r#"{"what":"Connected"}"#));
        sender.send(CoreEvent::from_message(
            3,
            r#"{"what":"AllTasksCompleted"}"#,
        ));
        sender.send(task("chain-1"));
        sender.send(subtask("sub-2"));

        let events = drain(&receiver);
        let kinds: Vec<_> = events.iter().map(|event| event.kind).collect();
        assert_eq!(
            kinds,
            [
                EventKind::Connection,
                EventKind::AllTasksCompleted,
                EventKind::TaskChain,
                EventKind::Overflow,
            ]
        );
        assert_eq!(events.last().expect("overflow").dropped, 2);
    }

    #[test]
    fn overflow_is_reported_only_after_the_queue_is_drained() {
        let (sender, receiver) = event_bus(2);
        sender.send(subtask("sub-1"));
        sender.send(subtask("sub-2"));
        sender.send(subtask("sub-3")); // drops sub-1
        sender.send(subtask("sub-4")); // drops sub-2

        // Read one surviving event: the queue is not empty yet, so no
        // overflow is reported in the middle of the surviving backlog.
        assert_eq!(receiver.try_recv().expect("sub-3").what, "sub-3");
        assert_eq!(receiver.try_recv().expect("sub-4").what, "sub-4");

        let overflow = receiver.try_recv().expect("overflow");
        assert_eq!(overflow.kind, EventKind::Overflow);
        assert_eq!(overflow.dropped, 2);
        assert_eq!(receiver.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn recv_timeout_reports_timeout_and_disconnect() {
        let (sender, receiver) = event_bus(2);
        assert!(matches!(
            receiver.recv_timeout(Duration::from_millis(10)),
            Err(RecvTimeoutError::Timeout)
        ));

        sender.send(task("StartUp"));
        assert_eq!(
            receiver
                .recv_timeout(Duration::from_millis(10))
                .expect("queued event")
                .what,
            "StartUp"
        );

        sender.close();
        assert!(matches!(
            receiver.recv_timeout(Duration::from_millis(10)),
            Err(RecvTimeoutError::Disconnected)
        ));
    }
}
