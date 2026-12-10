//! The transport boundary the coordinator talks to.
//!
//! The coordinator never calls Dxva2 itself. It issues typed operations to a [`Transport`], of which
//! there are two: the real one that supervises the isolated DDC worker, and a deterministic fake used
//! by tests. This is what lets every command be tested without hardware.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::supervisor::{Supervisor, SupervisorError, WorkerCommand};

/// Why a transport operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// The monitor is not present in this session.
    UnknownMonitor(String),
    /// The display positively does not offer the control.
    Unsupported(String),
    /// No response within the bound; the hardware outcome is unknown.
    Timeout(String),
    /// The channel failed.
    Transport(String),
    /// The worker answered something the coordinator cannot use.
    Protocol(String),
}

impl TransportError {
    /// Machine-readable kind carried over the wire and in CLI messages.
    pub fn kind(&self) -> &'static str {
        match self {
            TransportError::UnknownMonitor(_) => "unknown_monitor",
            TransportError::Unsupported(_) => "unsupported",
            TransportError::Timeout(_) => "timeout",
            TransportError::Transport(_) => "transport_error",
            TransportError::Protocol(_) => "protocol_error",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            TransportError::UnknownMonitor(message)
            | TransportError::Unsupported(message)
            | TransportError::Timeout(message)
            | TransportError::Transport(message)
            | TransportError::Protocol(message) => message,
        }
    }
}

/// One monitor as the coordinator sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorSummary {
    pub id: String,
    pub friendly_name: String,
    pub connector: String,
    pub primary: bool,
}

/// Current value and reported range of one control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlReading {
    pub minimum: Option<u64>,
    pub current: u64,
    pub maximum: Option<u64>,
    pub backend: String,
}

/// Result of one verified write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteOutcome {
    pub native_target: u64,
    pub observed: u64,
    pub backend: String,
}

impl WriteOutcome {
    pub fn verified(&self) -> bool {
        self.native_target == self.observed
    }
}

/// What the coordinator needs from the hardware side.
pub trait Transport {
    fn monitors(&mut self) -> Result<Vec<MonitorSummary>, TransportError>;
    fn read(&mut self, monitor: &str, control: &str) -> Result<ControlReading, TransportError>;
    fn write(
        &mut self,
        monitor: &str,
        control: &str,
        value: u64,
    ) -> Result<WriteOutcome, TransportError>;

    /// The display's own capabilities string, when it can be read.
    ///
    /// Used to validate a native value against what the panel advertises. A monitor that reports
    /// nothing gets `None`, which is not evidence of absence: the planner then falls back to the
    /// standard table or refuses, rather than inventing support.
    fn capabilities(&mut self, monitor: &str) -> Result<Option<String>, TransportError>;

    /// Diagnostic hook: peak number of operations that were inside this transport at once.
    ///
    /// Only the fake transport implements it; a real transport returns `None` because the worker
    /// boundary already makes overlap impossible.
    fn peak_concurrency(&self) -> Option<u32> {
        None
    }
}

fn value_of<T: serde::de::DeserializeOwned>(value: Value, what: &str) -> Result<T, TransportError> {
    serde_json::from_value(value)
        .map_err(|error| TransportError::Protocol(format!("worker returned an invalid {what}: {error}")))
}

/// The production transport: every call goes through the supervised worker process.
pub struct WorkerTransport {
    supervisor: Supervisor,
}

impl WorkerTransport {
    pub fn new(tray_executable: PathBuf) -> WorkerTransport {
        WorkerTransport {
            supervisor: Supervisor::new(WorkerCommand::internal(tray_executable)),
        }
    }

    pub fn with_supervisor(supervisor: Supervisor) -> WorkerTransport {
        WorkerTransport { supervisor }
    }

    pub fn supervisor_mut(&mut self) -> &mut Supervisor {
        &mut self.supervisor
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, TransportError> {
        self.supervisor.request(method, params).map_err(|error| match error {
            SupervisorError::Timeout { waited_ms } => TransportError::Timeout(format!(
                "the DDC worker did not answer within {waited_ms} ms; the hardware outcome is unknown"
            )),
            SupervisorError::Device(failure) => match failure.kind.as_str() {
                "unknown_monitor" => TransportError::UnknownMonitor(failure.message),
                "unsupported" => TransportError::Unsupported(failure.message),
                "timeout" => TransportError::Timeout(failure.message),
                "protocol_error" => TransportError::Protocol(failure.message),
                "transport_error" => TransportError::Transport(failure.message),
                other => TransportError::Transport(format!("{other}: {}", failure.message)),
            },
            SupervisorError::Protocol(reason) => TransportError::Protocol(reason),
            other => TransportError::Transport(other.message()),
        })
    }
}

impl Transport for WorkerTransport {
    fn monitors(&mut self) -> Result<Vec<MonitorSummary>, TransportError> {
        let result = self.call("monitors", Value::Null)?;
        #[derive(serde::Deserialize)]
        struct Entry {
            id: String,
            friendly_name: String,
            connector: String,
            builtin: bool,
        }
        #[derive(serde::Deserialize)]
        struct Body {
            monitors: Vec<Entry>,
        }
        let body: Body = value_of(result, "monitor list")?;
        Ok(body
            .monitors
            .into_iter()
            .filter(|entry| !entry.builtin)
            .map(|entry| MonitorSummary {
                id: entry.id,
                friendly_name: entry.friendly_name,
                connector: entry.connector,
                primary: false,
            })
            .collect())
    }

    fn capabilities(&mut self, monitor: &str) -> Result<Option<String>, TransportError> {
        match self.call("capabilities", json!({"monitor": monitor})) {
            Ok(result) => {
                #[derive(serde::Deserialize)]
                struct Body { raw: String }
                let body: Body = value_of(result, "capabilities reply")?;
                Ok(Some(body.raw))
            },
            // A display that cannot report its capabilities is not an error for the caller: it only
            // means a native value cannot be checked against the panel's own list.
            Err(TransportError::Unsupported(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read(&mut self, monitor: &str, control: &str) -> Result<ControlReading, TransportError> {
        let result = self.call("read", json!({"monitor": monitor, "control": control}))?;
        #[derive(serde::Deserialize)]
        struct Body {
            minimum: Option<u64>, value: u64, maximum: Option<u64>, backend: String,
        }
        let body: Body = value_of(result, "control reading")?;
        Ok(ControlReading {
            minimum: body.minimum,
            current: body.value,
            maximum: body.maximum,
            backend: body.backend,
        })
    }

    fn write(
        &mut self,
        monitor: &str,
        control: &str,
        value: u64,
    ) -> Result<WriteOutcome, TransportError> {
        let result = self.call(
            "write",
            json!({"monitor": monitor, "control": control, "value": value}),
        ).map_err(|error| match error {
            TransportError::Transport(message) => TransportError::Transport(format!("{message}; hardware outcome unknown")),
            TransportError::Protocol(message) => TransportError::Protocol(format!("{message}; hardware outcome unknown")),
            other => other,
        })?;
        #[derive(serde::Deserialize)]
        struct Body { observed: u64, write_backend: String }
        let body: Body = value_of(result, "write reply; hardware outcome unknown")?;
        Ok(WriteOutcome {
            native_target: value,
            observed: body.observed,
            backend: body.write_backend,
        })
    }
}

/// Deterministic transport for tests: no hardware, no processes.
#[derive(Default)]
pub struct FakeTransport {
    monitors: Vec<MonitorSummary>,
    values: HashMap<(String, String), u64>,
    maximum: u64,
    /// Number of operations currently inside the transport; used to prove serialization.
    pub in_flight: u32,
    pub max_in_flight: u32,
    pub writes: Vec<(String, String, u64)>,
    /// Fail the next write with this error.
    pub fail_next_write: Option<TransportError>,
    /// Report a different value than the one written.
    pub observe_offset: i64,
    /// A capabilities string the fake reports, so a test can exercise value validation.
    pub capabilities: Option<String>,
    /// Controls a monitor positively does not offer; reads and writes report `unsupported`.
    pub absent: Vec<(String, String)>,
    /// Writes that fail once with the given error, in registration order.
    pub failing_writes: Vec<(String, String, TransportError)>,
}

impl FakeTransport {
    /// No monitors at all: the launch-the-lifecycle tests need this as much as the single-monitor one.
    pub fn new() -> FakeTransport {
        FakeTransport {
            maximum: 100,
            ..FakeTransport::default()
        }
    }

    pub fn with_monitor(id: &str, name: &str) -> FakeTransport {
        FakeTransport {
            monitors: vec![MonitorSummary {
                id: id.to_string(),
                friendly_name: name.to_string(),
                connector: String::from("hdmi"),
                primary: true,
            }],
            maximum: 100,
            ..FakeTransport::default()
        }
    }

    pub fn with_value(mut self, monitor: &str, control: &str, value: u64) -> FakeTransport {
        self.values
            .insert((monitor.to_string(), control.to_string()), value);
        self
    }

    /// Add a second or third monitor with a deterministic identity.
    pub fn add_monitor(mut self, id: &str, name: &str) -> FakeTransport {
        self.monitors.push(MonitorSummary {
            id: id.to_string(),
            friendly_name: name.to_string(),
            connector: String::from("hdmi"),
            primary: false,
        });
        self
    }

    /// Record that a monitor positively does not offer a control.
    pub fn without_control(mut self, monitor: &str, control: &str) -> FakeTransport {
        self.absent
            .push((monitor.to_string(), control.to_string()));
        self
    }

    /// Simulate a display disappearing, for the reconnect path: what is read afterwards is a different
    /// connection generation, so nothing learned before may be reused.
    pub fn unplug(&mut self, monitor: &str) {
        self.monitors.retain(|entry| entry.id != monitor);
        self.values.retain(|(id, _), _| id != monitor);
    }

    /// Fail the first write of this control on this monitor with the given error.
    pub fn fail_write(
        mut self,
        monitor: &str,
        control: &str,
        error: TransportError,
    ) -> FakeTransport {
        self.failing_writes
            .push((monitor.to_string(), control.to_string(), error));
        self
    }

    fn enter(&mut self) {
        self.in_flight += 1;
        self.max_in_flight = self.max_in_flight.max(self.in_flight);
    }

    fn leave(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }
}

impl Transport for FakeTransport {
    fn capabilities(&mut self, _monitor: &str) -> Result<Option<String>, TransportError> {
        Ok(self.capabilities.clone())
    }

    fn monitors(&mut self) -> Result<Vec<MonitorSummary>, TransportError> {
        self.enter();
        let result = self.monitors.clone();
        self.leave();
        Ok(result)
    }

    fn peak_concurrency(&self) -> Option<u32> {
        Some(self.max_in_flight)
    }

    fn read(&mut self, monitor: &str, control: &str) -> Result<ControlReading, TransportError> {
        self.enter();
        if !self.monitors.iter().any(|entry| entry.id == monitor) {
            self.leave();
            return Err(TransportError::UnknownMonitor(format!(
                "monitor {monitor} is not present"
            )));
        }
        if self
            .absent
            .iter()
            .any(|(entry, field)| entry == monitor && field == control)
        {
            self.leave();
            return Err(TransportError::Unsupported(format!(
                "{control} is not offered by {monitor}"
            )));
        }
        let current = self
            .values
            .get(&(monitor.to_string(), control.to_string()))
            .copied()
            .unwrap_or(0);
        let result = ControlReading {
            minimum: Some(0),
            current: (current as i64 + self.observe_offset).max(0) as u64,
            maximum: Some(self.maximum),
            backend: String::from("fake"),
        };
        self.leave();
        Ok(result)
    }

    fn write(
        &mut self,
        monitor: &str,
        control: &str,
        value: u64,
    ) -> Result<WriteOutcome, TransportError> {
        self.enter();
        if let Some(error) = self.fail_next_write.take() {
            self.leave();
            return Err(error);
        }
        if let Some(index) = self
            .failing_writes
            .iter()
            .position(|(entry, field, _)| entry == monitor && field == control)
        {
            let (_, _, error) = self.failing_writes.remove(index);
            self.leave();
            return Err(error);
        }
        self.writes
            .push((monitor.to_string(), control.to_string(), value));
        self.values
            .insert((monitor.to_string(), control.to_string()), value);
        let observed = (value as i64 + self.observe_offset).max(0) as u64;
        let result = WriteOutcome {
            native_target: value,
            observed,
            backend: String::from("fake"),
        };
        self.leave();
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker_reply(result: Value) -> WorkerTransport {
        worker_response(crate::ipc::Response {
            id: 1, ok: true, result: Some(result), error: None,
        })
    }

    fn worker_response(response: crate::ipc::Response) -> WorkerTransport {
        let frame = crate::ipc::encode_frame(&response).unwrap();
        let bytes = frame.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
        let command = WorkerCommand {
            program: PathBuf::from("C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"),
            args: vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(),
                format!("$s=[Console]::OpenStandardOutput(); $b=[byte[]]({bytes}); $s.Write($b,0,$b.Length); $s.Flush(); Start-Sleep -Seconds 10")],
        };
        WorkerTransport::with_supervisor(Supervisor::with_timeouts(command,
            std::time::Duration::from_secs(5), std::time::Duration::from_secs(5)))
    }

    #[test]
    fn malformed_capabilities_reply_is_not_absent_capabilities() {
        let mut transport = worker_reply(json!({"raw": 42}));
        assert!(matches!(transport.capabilities("fixture"), Err(TransportError::Protocol(_))),
            "only a positive unsupported reply may become absent capabilities");
    }

    #[test]
    fn malformed_read_reply_never_invents_zero() {
        let mut transport = worker_reply(json!({"value": "lost", "backend": "fixture"}));
        assert!(matches!(transport.read("fixture", "brightness"), Err(TransportError::Protocol(_))),
            "an invalid reading is not an observed zero");
    }

    #[test]
    fn malformed_write_reply_is_unknown_not_acknowledged_unverified() {
        let mut transport = worker_reply(json!({"write_backend": "fixture"}));
        assert!(matches!(transport.write("fixture", "color_temperature", 8), Err(TransportError::Protocol(_))),
            "a lost readback must not become acknowledged preset mismatch");
    }

    #[test]
    fn a_worker_losing_the_write_response_keeps_the_outcome_unknown() {
        let mut transport = WorkerTransport::with_supervisor(Supervisor::with_timeouts(
            WorkerCommand { program: PathBuf::from("C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"),
                args: vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(),
                    "$r=[System.IO.BinaryReader]::new([Console]::OpenStandardInput()); $n=$r.ReadUInt32(); $null=$r.ReadBytes([int]$n); exit 0".into()] },
            std::time::Duration::from_secs(2), std::time::Duration::from_secs(5)));
        let error = transport.write("fixture", "brightness", 35).unwrap_err();
        assert_eq!(error.kind(), "transport_error");
        assert!(error.message().contains("unknown"), "lost write response must retain uncertainty: {error:?}");
        let supervisor = transport.supervisor_mut();
        assert!(!supervisor.is_running());
        assert!(supervisor.is_quarantined() || supervisor.last_termination().is_some_and(|exit| exit.confirmed),
            "a worker must be confirmed gone or quarantine the transport");
    }

    #[test]
    fn worker_failure_kinds_survive_the_supervisor_transport_boundary() {
        for kind in ["timeout", "protocol_error", "transport_error", "unknown_monitor", "unsupported"] {
            let mut transport = worker_response(crate::ipc::Response {
                id: 1, ok: false, result: None,
                error: Some(crate::ipc::Failure::new(kind, "fixture failure")),
            });
            let result = transport.capabilities("fixture");
            if kind == "unsupported" { assert_eq!(result, Ok(None)); }
            else {
                let error = result.unwrap_err();
                assert_eq!(error.kind(), kind);
                assert_eq!(error.message(), "fixture failure");
            }
        }
    }

    #[test]
    fn fake_transport_validates_monitor_identity() {
        let mut transport = FakeTransport::with_monitor("mon-a", "Panel");
        assert!(transport.read("mon-a", "brightness").is_ok());
        assert_eq!(
            transport.read("mon-b", "brightness").unwrap_err().kind(),
            "unknown_monitor"
        );
    }

    #[test]
    fn fake_transport_reports_a_mismatch_when_the_device_drifts() {
        let mut transport = FakeTransport::with_monitor("mon-a", "Panel");
        transport.observe_offset = 1;
        let outcome = transport.write("mon-a", "brightness", 40).expect("write");
        assert_eq!(outcome.observed, 41);
        assert!(!outcome.verified());
    }
}
