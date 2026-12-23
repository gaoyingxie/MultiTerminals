//! The wire protocol. This crate is the definition, and both Rust ends read it.
//!
//! EVERYTHING HERE IS A COMPATIBILITY SURFACE: a change here is a change to what an
//! installed daemon and an installed app say to each other, so it is judged against
//! `PROTOCOL_VERSION`. A field may be added, or one nothing reads dropped, without a
//! bump — nothing on this wire rejects an unknown key. Anything else raises it, and
//! the gate then refuses the mismatch by name instead of failing somewhere inside a
//! session: the older daemon is left to finish its terminals, never adopted and never
//! killed.
//!
//! `src/shared/protocol.ts` used to be the definition, and phase 1 kept a copy inside
//! the daemon (`daemon/src/protocol.rs`) while the app was still Electron and
//! TypeScript. Both are gone; a second Rust copy would be one wire format defined
//! twice inside one language, which is worse than the cross-language case because
//! nothing about it looks like a seam.
//!
//! Naming follows the TypeScript file, because that is where the shape is defined:
//! `Request` is the `req` payload (the client builds it, the daemon parses it),
//! `ClientMessage` is what a client sends, and `DaemonMessage` is what the daemon
//! sends back.
//!
//! The one thing worth reading twice: **lengths and offsets are counted in UTF-16
//! code units**, because they are `String.length` on the JavaScript side. `total`,
//! `since`, an `ack`'s `chars`, and the trim of the replay buffer are all the same
//! counter, and each client compares its own count against it to decide what a
//! reconnect has missed. Rust's `str::len()` counts UTF-8 BYTES, so using it here
//! would be wrong in a way that only shows up on non-ASCII output — and then only as
//! output that is silently never re-sent. `utf16_len` is the only correct way to
//! count for this wire.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The wire format's version, and the cutover marker (`docs/tauri-migration.md` §10.2).
///
/// **6 is not a format change.** The shape of every message is what 5 defined; what changed
/// is who speaks it. 5 was the version the Node daemon and the Rust daemon BOTH spoke, which
/// is what let phase 1 judge the Rust rewrite with the unmodified Electron app. The switch
/// retires the Electron app and the Node daemon together, so a daemon or client left over
/// from before must not be adopted by accident: the version gate turns that into a refusal
/// (`pty_client.rs` starts its own daemon and leaves the old one to finish its terminals),
/// where the same situation in a shared version number would be a session that quietly loses
/// its output.
pub const PROTOCOL_VERSION: u32 = 6;
/// Discovery file, relative to the daemon's `--dir`.
pub const DAEMON_FILE: &str = "daemon.json";
/// Daemon log, relative to the same directory.
pub const DAEMON_LOG: &str = "daemon.log";

/// Largest partial line a decoder will carry between chunks. Same value and same
/// reasoning as the TypeScript decoder: a legal line is bounded by the daemon's own
/// 256K-character batch cap plus JSON escaping, so anything past this is payload
/// rather than framing, and scanning restarts at the next newline instead of letting
/// a peer that never sends one grow this buffer without end.
const MAX_PARTIAL_LINE_CHARS: usize = 4 * 1024 * 1024;

/// Characters in a string, counted the way JavaScript counts them.
///
/// Not `len()` (UTF-8 bytes) and not `chars().count()` (Unicode scalar values). An
/// emoji is 2 here, a CJK character is 1, and the client's `String.length` agrees
/// with exactly this.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// What the daemon writes so a later app launch can find and authenticate it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonRecord {
    pub protocol: u32,
    /// Named pipe path (Windows) or unix socket path (elsewhere).
    pub pipe: String,
    pub token: String,
    pub pid: u32,
    /// ISO timestamp, for diagnostics only.
    #[serde(rename = "startedAt")]
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub token: String,
    pub protocol: u32,
    /// Free-form, for the log: who is connecting.
    #[serde(default)]
    pub client: String,
}

/// Requests. `rid` is the client's correlation id: the reply carries it back.
/// A request without a `rid` is fire-and-forget — `write`/`resize`/`ack` take that
/// path, because they are high frequency and nothing waits on them.
///
/// `cols` and `rows` are `f64` on purpose. The TypeScript side passes them through
/// `Math.floor(x) || 80`, so a fractional or zero value is a case that exists in the
/// wire format; typing them as integers here would turn a message the Node daemon
/// accepts into one this daemon drops.
///
/// `Serialize` as well as `Deserialize`, so the client builds the SAME type the
/// daemon parses rather than a parallel builder that could spell a field
/// differently. The `Unknown` arm is a parse-only convenience — serializing it would
/// write `{"m":"Unknown"}`, which no client does.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "m")]
pub enum Request {
    #[serde(rename = "create")]
    Create {
        id: String,
        cwd: String,
        title: String,
        shell: String,
        #[serde(default)]
        args: Vec<String>,
        /// Typed into the shell once it is up — how an agent tab starts.
        #[serde(default)]
        command: Option<String>,
        cols: f64,
        rows: f64,
    },
    #[serde(rename = "write")]
    Write { id: String, data: String },
    #[serde(rename = "resize")]
    Resize { id: String, cols: f64, rows: f64 },
    #[serde(rename = "ack")]
    Ack {
        id: String,
        #[serde(default)]
        chars: f64,
    },
    #[serde(rename = "kill")]
    Kill { id: String },
    /// `since` is how many characters of this session's output the client already
    /// has. A fresh client passes 0 (or omits it) and gets the whole buffer.
    #[serde(rename = "attach")]
    Attach {
        id: String,
        #[serde(default)]
        since: Option<f64>,
    },
    #[serde(rename = "list")]
    List,
    #[serde(rename = "titles")]
    Titles,
    /// Kill every session, then exit the daemon.
    #[serde(rename = "shutdown")]
    Shutdown,
    /// Anything this build does not know. The TypeScript daemon answers these with an
    /// error rather than dropping the connection, and callers there swallow that
    /// reply — which is exactly the silence the protocol version gate exists to turn
    /// into a decision.
    #[serde(other)]
    Unknown,
}

/// One line sent by a CLIENT: the opening `hello`, then requests.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "k")]
pub enum ClientMessage {
    #[serde(rename = "hello")]
    Hello { hello: Hello },
    #[serde(rename = "req")]
    Req {
        /// `null` (or absent) means fire-and-forget.
        #[serde(default)]
        rid: Option<u64>,
        req: Request,
    },
}

/// One line sent by the DAEMON — and the single declaration of that wire: the
/// daemon serializes this same type the client parses, so a field renamed on one
/// side only (which is exactly how `lastTitle` would break) cannot compile.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "k")]
pub enum DaemonMessage {
    #[serde(rename = "ready")]
    Ready { pid: u32 },
    #[serde(rename = "denied")]
    Denied { reason: String },
    #[serde(rename = "reply")]
    Reply {
        rid: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Buffered scrollback, sent once per attach and only to the attaching client.
    #[serde(rename = "replay")]
    Replay {
        id: String,
        #[serde(default)]
        data: String,
        #[serde(default)]
        total: usize,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "lastTitle")]
        last_title: Option<String>,
        /// The newest `OSC 7501` report this session published, for the same
        /// reason as `last_title`: the replay is a window onto the stream.
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "lastStatus")]
        last_status: Option<ProgramStatus>,
        /// Whether the pty is on the alternate screen right now. The replay is
        /// only a suffix and usually no longer contains `CSI ? 1049 h`.
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "altScreen")]
        alt_screen: Option<bool>,
    },
    #[serde(rename = "data")]
    Data {
        id: String,
        data: String,
        /// Present only when the report changed in this batch. Absent means
        /// "nothing new", not "no status".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<ProgramStatus>,
        /// Present only when the screen mode changed in this batch.
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "altScreen")]
        alt_screen: Option<bool>,
    },
    #[serde(rename = "exit")]
    Exit {
        id: String,
        #[serde(rename = "exitCode")]
        exit_code: i32,
    },
    /// A `k` this build does not know. Dropped rather than fatal, so a newer daemon
    /// adding a message cannot take an older client down.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// One program-status record (`OSC 7501`), verbatim from the program.
///
/// The protocol calls these `state` values; whether `working` means a spinner
/// is the renderer's decision, so the word is carried through unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramStatus {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// One session's shape for `list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub pid: u32,
    /// False once the process has exited (the record survives until killed).
    pub alive: bool,
    /// True while some client is receiving this session's output.
    pub attached: bool,
    #[serde(rename = "startedAt")]
    pub started_at: String,
}

/// One session's answer to `titles`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTitle {
    pub id: String,
    #[serde(rename = "lastTitle")]
    pub last_title: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "lastStatus"
    )]
    pub last_status: Option<ProgramStatus>,
}

/// What `create` and `attach` answer with.
#[derive(Debug, Clone, Deserialize)]
pub struct AttachResult {
    pub pid: u32,
    /// Characters replayed by this call.
    #[serde(default)]
    pub replay: usize,
    /// How much this session had produced when the snapshot was taken — the number
    /// the client stores as "what I already hold".
    #[serde(default)]
    pub total: usize,
}

// ---------------------------------------------------------------------------
// Outgoing messages
//
// `DaemonMessage` is the single declaration of the daemon's wire: it derives
// `Serialize` as well as `Deserialize`, so the daemon builds the same type the
// client parses and a field spelled differently on one side cannot compile.
// ---------------------------------------------------------------------------

pub fn encode<T: Serialize>(msg: &T) -> String {
    // Compact, like `JSON.stringify`. Field ORDER differs from the JavaScript side
    // and does not matter: both ends parse.
    let mut out = serde_json::to_string(msg).expect("a wire message is always serializable");
    out.push('\n');
    out
}

/// The client's opening line.
pub fn hello(token: &str, protocol: u32, client: &str) -> Value {
    json!({ "k": "hello", "hello": { "token": token, "protocol": protocol, "client": client } })
}

/// A `req` line. `rid` is `None` for the fire-and-forget messages.
pub fn request(rid: Option<u64>, req: &Request) -> Value {
    json!({ "k": "req", "rid": rid, "req": req })
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

/// Turn socket bytes into messages, one per newline-terminated line.
///
/// Stateful by design — one per connection, never shared. It carries two kinds of
/// half-received thing across chunks: the tail of a multi-byte UTF-8 character, and
/// the tail of a line.
///
/// The first is not a detail. Decoding each socket read on its own destroys a
/// character whose bytes straddle the boundary — the information needed to rejoin it
/// is gone the moment the chunk is a string. Measured on a real socket in the Node
/// daemon: 140,000 characters of box-drawing and CJK sent in 64 KB chunks arrived
/// with 10 U+FFFD and counted 140,006 characters, six MORE than were sent. The
/// inflated count is the serious half: a reconnect's `since` overshoots, the replay
/// comes back empty, and the output that was actually lost is never re-sent.
///
/// Generic over the message type because the two ends read different unions off the
/// same framing: the daemon reads `ClientMessage`, a client reads `DaemonMessage`.
pub struct LineDecoder<T> {
    /// Bytes of an unfinished UTF-8 character.
    pending_bytes: Vec<u8>,
    /// Decoded text with no newline yet.
    buffer: String,
    _msg: std::marker::PhantomData<T>,
}

impl<T> Default for LineDecoder<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> LineDecoder<T> {
    /// An empty decoder. No bound on `T`: building one never touches a message.
    pub fn new() -> Self {
        Self {
            pending_bytes: Vec::new(),
            buffer: String::new(),
            _msg: std::marker::PhantomData,
        }
    }
}

impl<T: serde::de::DeserializeOwned> LineDecoder<T> {
    /// Feed one socket chunk; returns every message it completes.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<T> {
        self.buffer
            .push_str(&decode_utf8(&mut self.pending_bytes, chunk));

        let mut messages = Vec::new();
        let mut start = 0usize;
        while let Some(nl) = self.buffer[start..].find('\n') {
            let line = &self.buffer[start..start + nl];
            start += nl + 1;
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<T>(line) {
                Ok(msg) => messages.push(msg),
                // A malformed line is dropped rather than fatal: the alternative is a
                // single corrupt byte taking the connection down with it.
                Err(_) => continue,
            }
        }
        self.buffer.drain(..start);
        if self.buffer.len() > MAX_PARTIAL_LINE_CHARS {
            self.buffer.clear();
        }
        messages
    }
}

/// Decode `chunk`, carrying an unfinished character over in `pending`.
///
/// This is `node:string_decoder`'s job, and the reason neither end loses characters
/// at read boundaries. Callers keep `pending` between calls; a session keeps one of
/// these for its pty output, a connection keeps one for its socket.
pub fn decode_utf8(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::with_capacity(pending.len());

    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                out.push_str(s);
                pending.clear();
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if let Ok(s) = std::str::from_utf8(&pending[..valid]) {
                    out.push_str(s);
                }
                match e.error_len() {
                    // The tail is an unfinished sequence, not a bad one. Keep it for
                    // the next chunk — this is the whole point.
                    None => {
                        pending.drain(..valid);
                        break;
                    }
                    // A genuinely invalid byte. One replacement character, step past
                    // it, keep going. `error_len` is always >= 1, so this makes
                    // progress.
                    Some(n) => {
                        out.push('\u{FFFD}');
                        pending.drain(..valid + n);
                    }
                }
            }
        }
    }

    out
}

// ---------------------------------------------------------------------------
// Timestamps
// ---------------------------------------------------------------------------

/// An ISO 8601 UTC timestamp for `unix_millis`, e.g. `2026-09-23T06:46:25.961Z`.
///
/// Written out rather than pulled from a crate: it is two dozen lines, and the
/// alternative is a dependency in binaries that are supposed to stay small. The shape
/// is not a style choice — `startedAt` on the daemon record, every `app.log` line, and
/// the `.bad-<stamp>` name an unreadable `workspace.json` is moved aside to all carry
/// it, so anything reading one is entitled to assume real ISO 8601 rather than "close
/// enough for a log".
pub fn iso8601(unix_millis: i64) -> String {
    let secs = unix_millis.div_euclid(1000);
    let millis = unix_millis.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);

    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    )
}

/// [`iso8601`] for now.
pub fn iso_now() -> String {
    let now = std::time::SystemTime::now();
    let millis = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    iso8601(millis)
}

/// Days since the Unix epoch to a civil date. Howard Hinnant's algorithm, exact for
/// the whole range we can be in.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_len_counts_the_way_javascript_does() {
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("中文"), 2, "CJK is one unit each");
        assert_eq!(utf16_len("🙂"), 2, "an emoji is a surrogate pair");
        // The distinction that matters: bytes, scalar values and UTF-16 units all
        // disagree here, and only the last one matches String.length.
        assert_eq!("🙂".len(), 4, "UTF-8 bytes");
        assert_eq!("🙂".chars().count(), 1, "scalar values");
        assert_eq!(utf16_len("🙂"), 2, "what the client will count");
    }

    #[test]
    fn a_character_split_across_chunks_survives() {
        // The measured failure: the boundary lands inside the emoji.
        let text = "a🙂b";
        let bytes = text.as_bytes();
        let mut pending = Vec::new();
        let mut got = String::new();
        for b in bytes {
            got.push_str(&decode_utf8(&mut pending, &[*b]));
        }
        assert_eq!(got, text);
        assert_eq!(utf16_len(&got), 4, "not 6, and no U+FFFD");
    }

    #[test]
    fn lines_split_across_chunks_are_rejoined() {
        let mut d: LineDecoder<ClientMessage> = LineDecoder::new();
        let line = "{\"k\":\"req\",\"rid\":7,\"req\":{\"m\":\"list\"}}\n";
        let (a, b) = line.split_at(20);
        assert!(
            d.push(a.as_bytes()).is_empty(),
            "half a line yields nothing"
        );
        let msgs = d.push(b.as_bytes());
        match msgs.as_slice() {
            [ClientMessage::Req {
                rid: Some(7),
                req: Request::List,
            }] => {}
            other => panic!("expected one list request with rid 7, got {other:?}"),
        }
    }

    #[test]
    fn fire_and_forget_requests_have_no_rid() {
        let mut d: LineDecoder<ClientMessage> = LineDecoder::new();
        let msgs = d
            .push(b"{\"k\":\"req\",\"rid\":null,\"req\":{\"m\":\"write\",\"id\":\"s1\",\"data\":\"x\"}}\n");
        match msgs.as_slice() {
            [ClientMessage::Req {
                rid: None,
                req: Request::Write { id, data },
            }] => {
                assert_eq!(id, "s1");
                assert_eq!(data, "x");
            }
            other => panic!("expected a write with no rid, got {other:?}"),
        }
    }

    #[test]
    fn an_unknown_request_is_an_error_not_a_dropped_connection() {
        let mut d: LineDecoder<ClientMessage> = LineDecoder::new();
        let msgs = d.push(b"{\"k\":\"req\",\"rid\":1,\"req\":{\"m\":\"invented\"}}\n");
        assert!(matches!(
            msgs.as_slice(),
            [ClientMessage::Req {
                req: Request::Unknown,
                ..
            }]
        ));
    }

    #[test]
    fn fractional_and_zero_grids_parse() {
        // `Math.floor(x) || 80` exists on the TypeScript side, so these are values
        // the wire format genuinely carries.
        let mut d: LineDecoder<ClientMessage> = LineDecoder::new();
        let msgs = d.push(b"{\"k\":\"req\",\"rid\":1,\"req\":{\"m\":\"resize\",\"id\":\"s\",\"cols\":80.5,\"rows\":0}}\n");
        match msgs.as_slice() {
            [ClientMessage::Req {
                req: Request::Resize { cols, rows, .. },
                ..
            }] => {
                assert_eq!(*cols, 80.5);
                assert_eq!(*rows, 0.0);
            }
            other => panic!("expected a resize, got {other:?}"),
        }
    }

    #[test]
    fn malformed_lines_are_dropped_and_the_next_one_still_parses() {
        let mut d: LineDecoder<ClientMessage> = LineDecoder::new();
        let msgs = d.push(b"not json at all\n{\"k\":\"req\",\"rid\":2,\"req\":{\"m\":\"list\"}}\n");
        assert_eq!(msgs.len(), 1, "the bad line is dropped, not fatal");
    }

    #[test]
    fn a_replay_with_no_title_omits_the_field() {
        // Serde must not write `"lastTitle": null`: the client reads absence as "keep
        // the durable name", and the TypeScript side writes it as absent
        // (`lastTitle: result.lastTitle ?? undefined`).
        let v = serde_json::to_value(DaemonMessage::Replay {
            id: "s1".into(),
            data: "".into(),
            total: 0,
            last_title: None,
            last_status: None,
            alt_screen: Some(false),
        })
        .unwrap();
        assert!(v.get("lastTitle").is_none());
        let v = serde_json::to_value(DaemonMessage::Replay {
            id: "s1".into(),
            data: "hi".into(),
            total: 2,
            last_title: Some("Claude".into()),
            last_status: None,
            alt_screen: Some(true),
        })
        .unwrap();
        assert_eq!(v["lastTitle"], "Claude");
        assert_eq!(v["altScreen"], true);
        assert!(v.get("lastStatus").is_none());
    }

    #[test]
    fn a_program_status_rides_with_the_data_and_the_replay() {
        let status = ProgramStatus {
            state: "working".into(),
            app: Some("pi".into()),
            kind: None,
        };
        let v = serde_json::to_value(DaemonMessage::Data {
            id: "s1".into(),
            data: "more".into(),
            status: Some(status.clone()),
            alt_screen: Some(true),
        })
        .unwrap();
        assert_eq!(v["status"]["state"], "working");
        assert_eq!(v["status"]["app"], "pi");
        assert!(v["status"].get("kind").is_none(), "absent, not null");
        assert_eq!(v["altScreen"], true);

        let v = serde_json::to_value(DaemonMessage::Replay {
            id: "s1".into(),
            data: "hi".into(),
            total: 2,
            last_title: None,
            last_status: Some(status),
            alt_screen: Some(true),
        })
        .unwrap();
        assert_eq!(v["lastStatus"]["state"], "working");
        assert_eq!(v["altScreen"], true);
    }

    #[test]
    fn the_client_reads_what_the_daemon_writes() {
        // The round trip that has no other guard: every message the daemon serializes
        // against the client's parser. A renamed field on one side only is a silent
        // deserialization miss, which is how a tab keeps the wrong name.
        let mut d: LineDecoder<DaemonMessage> = LineDecoder::new();
        let line: String = [
            encode(&DaemonMessage::Ready { pid: 42 }),
            encode(&DaemonMessage::Reply { rid: 7, ok: true, result: Some(json!({ "pid": 3 })), error: None }),
            encode(&DaemonMessage::Reply { rid: 8, ok: false, result: None, error: Some("no such session".into()) }),
            encode(&DaemonMessage::Replay { id: "s1".into(), data: "hi".into(), total: 2, last_title: Some("Claude".into()), last_status: None, alt_screen: Some(false) }),
            encode(&DaemonMessage::Data { id: "s1".into(), data: "more".into(), status: None, alt_screen: Some(true) }),
            encode(&DaemonMessage::Exit { id: "s1".into(), exit_code: 0 }),
            encode(&DaemonMessage::Denied { reason: "protocol 4 is not 5".into() }),
        ]
        .concat();

        let msgs = d.push(line.as_bytes());
        assert_eq!(msgs.len(), 7);
        assert!(matches!(msgs[0], DaemonMessage::Ready { pid: 42 }));
        match &msgs[1] {
            DaemonMessage::Reply {
                rid: 7,
                ok: true,
                result,
                ..
            } => {
                let parsed: AttachResult = serde_json::from_value(result.clone().unwrap()).unwrap();
                assert_eq!(parsed.pid, 3);
            }
            other => panic!("expected a successful reply, got {other:?}"),
        }
        assert!(
            matches!(&msgs[2], DaemonMessage::Reply { rid: 8, ok: false, error, .. } if error.as_deref() == Some("no such session"))
        );
        assert!(
            matches!(&msgs[3], DaemonMessage::Replay { id, data, total, last_title, .. }
                if id == "s1" && data == "hi" && *total == 2 && last_title.as_deref() == Some("Claude"))
        );
        assert!(matches!(&msgs[4], DaemonMessage::Data { data, .. } if data == "more"));
        assert!(matches!(msgs[5], DaemonMessage::Exit { exit_code: 0, .. }));
        assert!(matches!(&msgs[6], DaemonMessage::Denied { reason } if reason.contains("4")));
    }

    #[test]
    fn what_the_client_builds_is_what_the_daemon_parses() {
        // The other direction, through `Serialize` on the shared `Request`: the client
        // builds the same type the daemon reads, so a field spelled differently on one
        // side cannot compile.
        let attach = request(
            Some(1),
            &Request::Attach {
                id: "s1".into(),
                since: Some(0.0),
            },
        );
        let write = request(
            None,
            &Request::Write {
                id: "s1".into(),
                data: "ls\n".into(),
            },
        );
        let create = request(
            Some(2),
            &Request::Create {
                id: "s1".into(),
                cwd: "C:\\tmp".into(),
                title: "t".into(),
                shell: "pwsh.exe".into(),
                args: vec!["-NoLogo".into()],
                command: None,
                cols: 80.0,
                rows: 24.0,
            },
        );
        let line: String = [
            encode(&hello("tok", PROTOCOL_VERSION, "app 1")),
            encode(&attach),
            encode(&write),
            encode(&create),
        ]
        .concat();

        let mut d: LineDecoder<ClientMessage> = LineDecoder::new();
        let msgs = d.push(line.as_bytes());
        assert_eq!(msgs.len(), 4);
        match &msgs[0] {
            ClientMessage::Hello { hello } => {
                assert_eq!(hello.token, "tok");
                assert_eq!(hello.protocol, PROTOCOL_VERSION);
                assert_eq!(hello.client, "app 1");
            }
            other => panic!("expected hello, got {other:?}"),
        }
        assert!(
            matches!(&msgs[1], ClientMessage::Req { rid: Some(1), req: Request::Attach { since: Some(s), .. } } if *s == 0.0)
        );
        assert!(matches!(
            &msgs[2],
            ClientMessage::Req {
                rid: None,
                req: Request::Write { .. }
            }
        ));
        assert!(
            matches!(&msgs[3], ClientMessage::Req { req: Request::Create { cols, rows, .. }, .. } if *cols == 80.0 && *rows == 24.0)
        );
    }

    #[test]
    fn the_timestamp_shape_is_the_one_every_reader_assumes() {
        let s = iso_now();
        assert_eq!(s.len(), 24, "{s}");
        assert!(s.ends_with('Z'), "{s}");
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[10..11], "T");
        assert_eq!(&s[13..14], ":");
    }

    #[test]
    fn known_instants_so_the_day_arithmetic_is_checked_not_assumed() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
        // A leap day, because February is where this arithmetic goes wrong.
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    #[test]
    fn a_known_millisecond_stamp_matches_javascript() {
        // `new Date(0).toISOString()` and `new Date(1756909585961).toISOString()`.
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_756_909_585_961), "2025-09-03T14:26:25.961Z");
    }
}
