//! The newest OSC 0/2 window title and OSC 7501 program status in a pty's
//! output, read as it streams past.
//!
//! The daemon is the only process that sees a session's output while the app is
//! closed, and a tab that reattaches has to come back saying what its agent is
//! doing NOW. The renderer can only recover that from the replayed scrollback,
//! and the replay is a window onto the stream (256 KB) — the last title frame is
//! routinely pushed out of it, which is the "sometimes the title does not update
//! after a restart" report. The same is true of an `OSC 7501` program status: a
//! long run's `working` report is at the START of the output, not in the tail.
//!
//! **Extraction only, never interpretation.** Whether a title says "working",
//! what the task is called, and which titles to throw away are decided in one
//! place — `src/renderer/agent-state.ts` / `program-status.ts`, on the raw
//! string (and the state word) this returns. A second opinion on the same
//! protocol here would be a second set of rules to keep in step.
//!
//! Which sequences count: OSC 0 and OSC 2, exactly the two xterm fires
//! `onTitleChange` for (OSC 1, the icon name, does not). Terminated by BEL, by
//! ST (`ESC \`), or by the C1 form of ST.
//!
//! OSC 7501 is the Program Status Protocol: `state=working:app=pi[:kind=…]`.
//! Only the root report is read; `?` is a feature query (or its reply), not a
//! report, and is ignored. The message pair (`msg=`, base64) is not decoded —
//! this app shows the state, not the agent's prose.
//!
//! Indexing note: this walks BYTE offsets, where the TypeScript walks UTF-16 code
//! units. That is safe here and not by luck — every byte the scanner branches on
//! is either ASCII (ESC, `]`, digits, `;`, BEL) or the first byte of the C1
//! terminator, so a byte offset and a code-unit offset only ever differ across
//! characters the scanner skips over whole. The two places where the difference
//! would show are the length caps, and both go through `utf16_len` for exactly
//! that reason.

use multiterminals_protocol::{utf16_len, ProgramStatus};

/// Longest OSC 0/2 payload accepted as a window title.
pub const MAX_OSC_TITLE_CHARS: usize = 1024;

/// Longest OSC 7501 payload accepted.
///
/// The protocol's own encoded limit is 2732 bytes (a 2048-byte message in
/// base64 plus the pairs around it); this is that with room to spare.
pub const MAX_OSC_STATUS_CHARS: usize = 4096;

/// Longest half-received sequence carried between chunks.
///
/// Sized for the largest sequence this module reads (a maximal status report), so
/// a legal one split anywhere is completed rather than dropped. Its other job is
/// bounding the damage from a payload this module does not care about and cannot
/// see the end of: OSC 52 (clipboard, base64) and OSC 1337 (inline images) run to
/// megabytes, and holding one per session — re-scanning the same growing prefix
/// on every chunk — is how a chatty terminal turns this into a memory leak.
pub const MAX_OSC_PENDING_CHARS: usize = MAX_OSC_STATUS_CHARS + 64;

/// The terminal's answer to the program-status capability query.
///
/// The protocol says a supporting terminal replies with the same body. pi only
/// sends `state=…` reports after this arrives, so a terminal that reads 7501 but
/// never answers is a terminal that sees nothing at all. Terminated by ST, the
/// form the reference program both writes and recognises.
pub const PROGRAM_STATUS_QUERY_REPLY: &str = "\x1b]7501;?\x1b\\";

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
/// C1 string terminator, U+009C — the single-byte spelling of `ESC \`, and two
/// bytes in UTF-8.
const ST_C1_LEAD: u8 = 0xc2;
const ST_C1_TRAIL: u8 = 0x9c;

pub struct OscScan {
    /// The last complete OSC 0/2 title in this chunk, or None when the chunk
    /// carried none.
    ///
    /// An EMPTY string is a title, not an absence: it is what a program publishes
    /// to clear the window title, and the caller has to pass it on so the label
    /// falls back. Only `None` means "nothing happened here".
    pub title: Option<String>,
    /// The last complete OSC 7501 report in this chunk, or None when the chunk
    /// carried none. A report is only produced for a well-formed root record.
    pub status: Option<ProgramStatus>,
    /// The program asked whether this terminal supports OSC 7501. The caller
    /// answers on the pty's input — see `PROGRAM_STATUS_QUERY_REPLY`.
    pub status_query: bool,
    /// Unfinished tail to hand back on the next chunk.
    pub pending: String,
}

/// Read the title and program status out of one chunk, carrying any half-received
/// sequence over.
///
/// Stateless on purpose: the caller owns `pending` and threads it back in, which
/// is the same shape `agent-state.ts` and `layout.ts` use for their rules — and
/// it makes every case below testable without a terminal.
pub fn scan_osc(pending: &str, chunk: &str) -> OscScan {
    let buf = if pending.is_empty() {
        chunk.to_string()
    } else {
        let mut s = String::with_capacity(pending.len() + chunk.len());
        s.push_str(pending);
        s.push_str(chunk);
        s
    };
    let bytes = buf.as_bytes();

    let mut title: Option<String> = None;
    let mut status: Option<ProgramStatus> = None;
    let mut status_query = false;
    let mut tail = "";
    let mut pos = 0usize;

    while let Some(esc) = find_byte(bytes, ESC, pos) {
        // A lone `ESC`, or `ESC ]` with the code still to come: the rest of the
        // sequence is in the next chunk.
        if esc + 2 > bytes.len() {
            tail = &buf[esc..];
            break;
        }
        // Not an OSC introducer. Step past the ESC and keep looking — the bytes
        // between belong to whatever sequence this ESC was part of.
        if bytes[esc + 1] != b']' {
            pos = esc + 1;
            continue;
        }

        let mut j = esc + 2;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == bytes.len() {
            tail = &buf[esc..]; // the numeric code itself is split
            break;
        }
        if bytes[j] != b';' {
            pos = esc + 2; // `ESC ] <something not a code>`: not a string sequence
            continue;
        }

        let body = j + 1;
        let code = &buf[esc + 2..j];
        // OSC 0/2 are titles; OSC 7501 is the program status this daemon also
        // remembers. Everything else — OSC 1 (icon name), OSC 52 (clipboard),
        // OSC 1337 (images) — is skipped. Resuming inside such a payload is safe
        // and is what xterm itself does: a payload containing a real ESC starts a
        // new sequence.
        let is_title = code == "0" || code == "2";
        let is_status = code == "7501";
        if !is_title && !is_status {
            pos = body;
            continue;
        }

        let Some(term) = find_terminator(bytes, body) else {
            tail = &buf[esc..];
            break;
        };
        if term.abort {
            // A bare ESC inside the payload ends the sequence the way xterm ends
            // it: the OSC is abandoned (no title) and parsing restarts at that
            // ESC, which may itself introduce the next sequence.
            pos = term.at;
            continue;
        }

        let text = &buf[body..term.at];
        if is_title {
            // Over the cap: not a title, and not worth failing over — the previous
            // one stands. (The renderer's own bound is 512, so anything past this
            // was never going to be displayed either.)
            if utf16_len(text) <= MAX_OSC_TITLE_CHARS {
                title = Some(text.to_string());
            }
        } else if text.starts_with('?') {
            // The capability query (or a reply carrying extra pairs). A terminal
            // that supports the protocol answers it; pi waits for that answer
            // before it sends any report.
            status_query = true;
        } else if let Some(report) = parse_program_status(text) {
            // The last report in a chunk wins, the same rule the title follows.
            status = Some(report);
        }
        pos = term.next;
    }

    if utf16_len(tail) > MAX_OSC_PENDING_CHARS {
        tail = "";
    }
    OscScan {
        title,
        status,
        status_query,
        pending: tail.to_string(),
    }
}

/// Decode one `OSC 7501` payload into the root record, or None when it is not one.
///
/// `state` is required; `app` and `kind` are optional pairs the protocol defines.
/// Everything else (notably the base64 `msg`) is ignored. Values are bounded and
/// restricted before being carried around: this is program-controlled data and
/// the protocol already limits them to short tokens.
fn parse_program_status(payload: &str) -> Option<ProgramStatus> {
    // `?` is the feature query (and the reply to it), never a report. A report
    // with no `state` is malformed for our purposes.
    if payload.starts_with('?') || utf16_len(payload) > MAX_OSC_STATUS_CHARS {
        return None;
    }

    let mut state: Option<&str> = None;
    let mut app: Option<&str> = None;
    let mut kind: Option<&str> = None;
    for pair in payload.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "state" => state = Some(value),
            "app" => app = Some(value),
            "kind" => kind = Some(value),
            _ => {}
        }
    }

    let state = bounded_token(state?, 32)?;
    Some(ProgramStatus {
        state,
        app: app.and_then(|v| bounded_token(v, 64)),
        kind: kind.and_then(|v| bounded_token(v, 64)),
    })
}

/// A non-empty protocol token, kept only if it is short and syntactically plain.
///
/// The program-status grammar uses `[A-Za-z0-9_.+-]` for `app` and words for the
/// rest. Refusing anything else is deliberate: an unrecognised value must fall
/// back to the title/output signals rather than be carried into the UI.
fn bounded_token(value: &str, max: usize) -> Option<String> {
    if value.is_empty() || value.len() > max {
        return None;
    }
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+'))
        .then(|| value.to_string())
}

fn find_byte(bytes: &[u8], needle: u8, from: usize) -> Option<usize> {
    bytes[from.min(bytes.len())..]
        .iter()
        .position(|b| *b == needle)
        .map(|i| i + from)
}

struct Terminator {
    at: usize,
    next: usize,
    abort: bool,
}

/// Where the sequence starting at `from` ends, or None when it runs off the end.
///
/// Both endings count: the BEL every shell and agent CLI in this project uses,
/// and the ST (`ESC \`) the standard specifies and a C1 implementation emits as a
/// single 0x9C byte.
fn find_terminator(bytes: &[u8], from: usize) -> Option<Terminator> {
    let mut i = from;
    while i < bytes.len() {
        let b = bytes[i];
        if b == BEL {
            return Some(Terminator {
                at: i,
                next: i + 1,
                abort: false,
            });
        }
        if b == ST_C1_LEAD && i + 1 < bytes.len() && bytes[i + 1] == ST_C1_TRAIL {
            return Some(Terminator {
                at: i,
                next: i + 2,
                abort: false,
            });
        }
        // A trailing 0xC2 with nothing after it could be the C1 terminator split
        // down the middle, so it is not a terminator and not an abort either.
        if b == ST_C1_LEAD && i + 1 == bytes.len() {
            return None;
        }
        if b == ESC {
            if i + 1 == bytes.len() {
                return None; // could be an ST split down the middle
            }
            if bytes[i + 1] == b'\\' {
                return Some(Terminator {
                    at: i,
                    next: i + 2,
                    abort: false,
                });
            }
            return Some(Terminator {
                at: i,
                next: i,
                abort: true,
            });
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(chunks: &[&str]) -> (Option<String>, String) {
        let mut pending = String::new();
        let mut last = None;
        for c in chunks {
            let s = scan_osc(&pending, c);
            pending = s.pending;
            if s.title.is_some() {
                last = s.title;
            }
        }
        (last, pending)
    }

    fn scan_status(chunks: &[&str]) -> Option<ProgramStatus> {
        let mut pending = String::new();
        let mut last = None;
        for c in chunks {
            let s = scan_osc(&pending, c);
            pending = s.pending;
            if s.status.is_some() {
                last = s.status;
            }
        }
        last
    }

    #[test]
    fn osc_0_terminated_by_bel() {
        let (title, pending) = scan(&["\x1b]0;my task\x07"]);
        assert_eq!(title.as_deref(), Some("my task"));
        assert_eq!(pending, "");
    }

    #[test]
    fn osc_2_terminated_by_st() {
        let (title, _) = scan(&["\x1b]2;build\x1b\\"]);
        assert_eq!(title.as_deref(), Some("build"));
    }

    #[test]
    fn osc_2_terminated_by_the_c1_form_of_st() {
        let (title, _) = scan(&["\x1b]2;café\u{009c}"]);
        assert_eq!(title.as_deref(), Some("café"));
    }

    #[test]
    fn osc_1_is_the_icon_name_and_is_not_a_title() {
        let (title, _) = scan(&["\x1b]1;icon\x07"]);
        assert_eq!(title, None);
    }

    #[test]
    fn an_empty_title_is_a_title_not_an_absence() {
        // What a program publishes to CLEAR the title. The caller needs it.
        let (title, _) = scan(&["\x1b]0;\x07"]);
        assert_eq!(title.as_deref(), Some(""));
    }

    #[test]
    fn the_last_title_in_a_chunk_wins() {
        let (title, _) = scan(&["\x1b]0;first\x07\x1b]0;second\x07"]);
        assert_eq!(title.as_deref(), Some("second"));
    }

    #[test]
    fn a_title_split_across_chunks_is_rejoined() {
        // One byte at a time, which is the worst case a socket can produce.
        let whole = "\x1b]0;split me\x07";
        let parts: Vec<&str> = whole
            .char_indices()
            .map(|(i, c)| &whole[i..i + c.len_utf8()])
            .collect();
        let (title, pending) = scan(&parts);
        assert_eq!(title.as_deref(), Some("split me"));
        assert_eq!(pending, "");
    }

    #[test]
    fn a_bare_esc_inside_the_payload_abandons_the_sequence() {
        // xterm's behaviour, and the reason a payload containing a real ESC can
        // introduce the next sequence instead of being swallowed.
        let (title, _) = scan(&["\x1b]0;broken\x1b]0;recovered\x07"]);
        assert_eq!(title.as_deref(), Some("recovered"));
    }

    #[test]
    fn a_title_over_the_cap_is_ignored_and_the_previous_one_stands() {
        let long = "x".repeat(MAX_OSC_TITLE_CHARS + 1);
        let (title, _) = scan(&[&format!("\x1b]0;ok\x07\x1b]0;{long}\x07")]);
        assert_eq!(title.as_deref(), Some("ok"));
    }

    #[test]
    fn an_unterminated_megabyte_is_dropped_rather_than_held() {
        // OSC 52 and OSC 1337 run to megabytes. Holding one per session and
        // re-scanning it on every chunk is the memory leak this bounds.
        let huge = format!("\x1b]1337;File={}", "A".repeat(8192));
        let (_, pending) = scan(&[&huge]);
        assert_eq!(pending, "", "past the cap the tail is dropped");
    }

    #[test]
    fn a_non_osc_escape_sequence_is_stepped_over() {
        // A CSI colour code before the title must not derail the scan.
        let (title, _) = scan(&["\x1b[38;5;208m\x1b]0;after colour\x07"]);
        assert_eq!(title.as_deref(), Some("after colour"));
    }

    #[test]
    fn cjk_and_emoji_in_a_title_survive() {
        let (title, _) = scan(&["\x1b]0;修复登录页 🙂\x07"]);
        assert_eq!(title.as_deref(), Some("修复登录页 🙂"));
    }

    #[test]
    fn program_status_is_read_from_its_st_terminated_report() {
        // Exactly what pi emits (`formatProgramStatus`): ST, not BEL.
        let status = scan_status(&["\x1b]7501;state=working:app=pi\x1b\\"]).expect("a report");
        assert_eq!(status.state, "working");
        assert_eq!(status.app.as_deref(), Some("pi"));
        assert_eq!(status.kind, None);
    }

    #[test]
    fn program_status_also_accepts_bel_and_keeps_kind() {
        let status =
            scan_status(&["\x1b]7501;state=blocked:kind=permission\x07"]).expect("a report");
        assert_eq!(status.state, "blocked");
        assert_eq!(status.kind.as_deref(), Some("permission"));
    }

    #[test]
    fn a_status_query_is_not_a_report() {
        // The feature-detection query, and the terminal's reply to it.
        assert_eq!(scan_status(&["\x1b]7501;?\x1b\\"]), None);
        assert_eq!(scan_status(&["\x1b]7501;?state=working\x1b\\"]), None);
    }

    #[test]
    fn a_status_query_is_reported_as_a_query() {
        let s = scan_osc("", "\x1b]7501;?\x1b\\");
        assert!(s.status_query);
        assert!(s.status.is_none());
        assert_eq!(s.pending, "");
    }

    #[test]
    fn a_report_is_not_a_query() {
        let s = scan_osc("", "\x1b]7501;state=working\x1b\\");
        assert!(!s.status_query);
        assert!(s.status.is_some());
    }

    #[test]
    fn the_query_reply_is_an_osc_7501_st_sequence() {
        assert_eq!(PROGRAM_STATUS_QUERY_REPLY.as_bytes().first(), Some(&0x1b));
        assert!(PROGRAM_STATUS_QUERY_REPLY.starts_with("\x1b]7501;?"));
        assert!(PROGRAM_STATUS_QUERY_REPLY.ends_with("\x1b\\"));
    }

    #[test]
    fn a_malformed_status_is_ignored_rather_than_guessed() {
        assert_eq!(scan_status(&["\x1b]7501;app=pi\x1b\\"]), None, "no state");
        assert_eq!(
            scan_status(&["\x1b]7501;state=\x1b\\"]),
            None,
            "empty state"
        );
        assert_eq!(
            scan_status(&["\x1b]7501;state=work ing\x1b\\"]),
            None,
            "not a token"
        );
        assert_eq!(
            scan_status(&["\x1b]7501;state=working"]),
            None,
            "not terminated"
        );
    }

    #[test]
    fn the_last_status_in_a_chunk_wins() {
        let status = scan_status(&["\x1b]7501;state=working\x1b\\\x1b]7501;state=done\x1b\\"])
            .expect("a report");
        assert_eq!(status.state, "done");
    }

    #[test]
    fn a_status_split_across_chunks_is_rejoined() {
        let whole = "\x1b]7501;state=working:app=pi\x1b\\";
        let parts: Vec<&str> = whole
            .char_indices()
            .map(|(i, c)| &whole[i..i + c.len_utf8()])
            .collect();
        let status = scan_status(&parts).expect("a report");
        assert_eq!(status.state, "working");
    }

    #[test]
    fn a_title_and_a_status_in_the_same_chunk_both_survive() {
        let s = scan_osc("", "\x1b]0;build\x07\x1b]7501;state=working:app=pi\x1b\\");
        assert_eq!(s.title.as_deref(), Some("build"));
        assert_eq!(s.status.as_ref().map(|p| p.state.as_str()), Some("working"));
        assert_eq!(s.pending, "");
    }

    #[test]
    fn a_status_over_the_cap_is_ignored_and_the_previous_one_stands() {
        let long = "x".repeat(MAX_OSC_STATUS_CHARS + 1);
        let status = scan_status(&[
            "\x1b]7501;state=working\x1b\\",
            &format!("\x1b]7501;state=done:kind={long}\x1b\\"),
        ])
        .expect("the earlier report");
        assert_eq!(status.state, "working");
    }
}
