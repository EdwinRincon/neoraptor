//! The real Docker behind a socket where a test can withhold, change, or replace the answer
//! to a single request, and count what was sent.

// Each test program uses only a part of it.
#![allow(dead_code)]

use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::sleep;

const DOCKER: &str = "/var/run/docker.sock";
const LOOK_EVERY: Duration = Duration::from_millis(10);
const HELD_WITHIN: Duration = Duration::from_secs(30);

// Parts of a request line, such as `POST /v1.51/containers/create?name=x HTTP/1.1`.
pub const CREATE: &str = "/containers/create";
pub const START: &str = "/start";
pub const STOP: &str = "/stop";
pub const REMOVE: &str = "DELETE ";

/// What happens to a request instead of passing it on.
#[derive(Debug, Clone, Copy)]
pub enum Action {
    /// Docker never gets it, and the client gets this status.
    Answer(u16),
    /// Docker gets it when the rule is removed, and never if the client closes before.
    HoldRequest,
    /// Docker carries it out, and the client gets the answer when the rule is removed.
    HoldAnswer,
    /// Docker carries it out, and its answer to a create then contains a warning.
    AddWarning,
}

struct Request {
    line: String,
    delivered: bool,
}

#[derive(Default)]
struct State {
    rules: Vec<(String, Action)>,
    requests: Vec<Request>,
    /// The lines of the requests that are held now.
    held: Vec<String>,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<State>>);

pub struct DockerProxy {
    socket: String,
    shared: Shared,
}

impl DockerProxy {
    /// Runs as long as the test's runtime.
    pub fn start(socket: &Path) -> Self {
        let listener = UnixListener::bind(socket).expect("a socket");
        let shared = Shared::default();
        let connections = shared.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(serve(client, connections.clone()));
            }
        });
        Self {
            socket: socket.to_str().expect("a path").to_owned(),
            shared,
        }
    }

    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// Applies `action` to each later request whose first line contains `fragment`.
    pub fn on(&self, fragment: &str, action: Action) {
        self.shared
            .state()
            .rules
            .push((fragment.to_owned(), action));
    }

    /// Removes every rule, which also lets go of everything that is held.
    pub fn forward_all(&self) {
        self.shared.state().rules.clear();
    }

    /// How many such requests the client sent.
    pub fn sent(&self, fragment: &str) -> usize {
        self.count(|request| request.line.contains(fragment))
    }

    /// How many such requests Docker got.
    pub fn delivered(&self, fragment: &str) -> usize {
        self.count(|request| request.delivered && request.line.contains(fragment))
    }

    /// Whether such a request is held, and its client still waits.
    pub fn holds(&self, fragment: &str) -> bool {
        let state = self.shared.state();
        state.held.iter().any(|line| line.contains(fragment))
    }

    pub async fn until_held(&self, fragment: &str) {
        let asked = Instant::now();
        while !self.holds(fragment) {
            assert!(asked.elapsed() < HELD_WITHIN, "no {fragment:?} was held");
            sleep(LOOK_EVERY).await;
        }
    }

    fn count(&self, matches: impl Fn(&Request) -> bool) -> usize {
        let state = self.shared.state();
        state.requests.iter().filter(|one| matches(one)).count()
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn action(&self, line: &str) -> Option<Action> {
        let state = self.state();
        let mut rules = state.rules.iter();
        rules
            .find(|(fragment, _)| line.contains(fragment))
            .map(|(_, action)| *action)
    }

    fn add(&self, line: &str) -> usize {
        let mut state = self.state();
        state.requests.push(Request {
            line: line.to_owned(),
            delivered: false,
        });
        state.requests.len() - 1
    }

    fn mark_delivered(&self, request: usize) {
        self.state().requests[request].delivered = true;
    }

    /// Waits until no rule applies to `line`. An error if the client closes before.
    async fn hold(&self, line: &str, client: &mut UnixStream) -> io::Result<()> {
        let _held = Held::new(self, line);
        while self.action(line).is_some() {
            tokio::select! {
                // First, so that a request is never delivered for a client that is gone.
                biased;
                // A client sends nothing while it waits for an answer.
                _ = client.read_u8() => return Err(ErrorKind::ConnectionAborted.into()),
                () = sleep(LOOK_EVERY) => {}
            }
        }
        Ok(())
    }
}

struct Held<'a> {
    shared: &'a Shared,
    line: &'a str,
}

impl<'a> Held<'a> {
    fn new(shared: &'a Shared, line: &'a str) -> Self {
        shared.state().held.push(line.to_owned());
        Self { shared, line }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        if let Some(index) = state.held.iter().position(|line| line == self.line) {
            state.held.remove(index);
        }
    }
}

/// One connection of the client, with one of its own to Docker.
async fn serve(mut client: UnixStream, shared: Shared) -> io::Result<()> {
    let mut docker = UnixStream::connect(DOCKER).await?;
    let (mut request, mut answer) = (Vec::new(), Vec::new());
    loop {
        tokio::select! {
            read = client.read_buf(&mut request) => {
                if read? == 0 {
                    return Ok(());
                }
                if message_length(&request).is_some_and(|length| request.len() >= length) {
                    pass_on(&request, &mut client, &mut docker, &shared).await?;
                    request.clear();
                }
            }
            read = docker.read_buf(&mut answer) => {
                if read? == 0 {
                    return Ok(());
                }
                client.write_all(&answer).await?;
                answer.clear();
            }
        }
    }
}

/// Applies the rule for one complete request. The rest of Docker's answer follows in
/// [`serve`].
async fn pass_on(
    request: &[u8],
    client: &mut UnixStream,
    docker: &mut UnixStream,
    shared: &Shared,
) -> io::Result<()> {
    let text = String::from_utf8_lossy(request);
    let line = text.lines().next().unwrap_or_default();
    let number = shared.add(line);
    let action = shared.action(line);
    match action {
        Some(Action::Answer(status)) => {
            let body = r#"{"message":"from the test"}"#;
            let head = format!("HTTP/1.1 {status} Test\r\nContent-Type: application/json");
            return client.write_all(&message(&head, body)).await;
        }
        Some(Action::HoldRequest) => shared.hold(line, client).await?,
        Some(Action::HoldAnswer | Action::AddWarning) | None => {}
    }
    shared.mark_delivered(number);
    docker.write_all(request).await?;
    match action {
        Some(Action::HoldAnswer) => {
            let mut answer = Vec::new();
            docker.read_buf(&mut answer).await?;
            shared.hold(line, client).await?;
            client.write_all(&answer).await
        }
        Some(Action::AddWarning) => {
            let answer = with_warning(&complete_message(docker).await?);
            client.write_all(&answer).await
        }
        Some(Action::Answer(_) | Action::HoldRequest) | None => Ok(()),
    }
}

async fn complete_message(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while message_length(&bytes).is_none_or(|length| bytes.len() < length) {
        if stream.read_buf(&mut bytes).await? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(bytes)
}

/// The length of the head and the body. `None` while the head is incomplete.
fn message_length(bytes: &[u8]) -> Option<usize> {
    let end = bytes.windows(4).position(|four| four == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
    assert!(!head.contains("transfer-encoding:"), "no length: {head}");
    let body = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |length| length.trim().parse().expect("a length"));
    Some(end + body)
}

fn with_warning(answer: &[u8]) -> Vec<u8> {
    let text = std::str::from_utf8(answer).expect("text");
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    let changed = body.replace(r#""Warnings":[]"#, r#""Warnings":["from the test"]"#);
    assert_ne!(changed, body, "Docker's answer has another form: {body}");
    let head: Vec<&str> = head
        .lines()
        .filter(|line| !line.to_ascii_lowercase().starts_with("content-length:"))
        .collect();
    message(&head.join("\r\n"), &changed)
}

fn message(head: &str, body: &str) -> Vec<u8> {
    format!("{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}
