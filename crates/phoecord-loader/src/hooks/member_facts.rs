//! What the plugins know of a member list row, for PhoeCord's marks there on macOS
//! ([`super::member_nodes`]): the plugins run in the proxy and the loader sees no gateway event, so
//! a row is asked about (`member.get`) off the thread that draws it, and drawn again when the
//! answer changed. Who is in voice comes by [`super::voice_feed`] instead.

use super::ask::{self, Asked};
use crate::ipc::{Msg, WireRow};
use std::sync::Arc;
use std::time::Duration;

/// How old a row's answer gets before it is asked again, at its next draw.
const STALE: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(1);

/// The rows asked about, by server (0 while the open one is not known) and user.
pub type Rows = Arc<Asked<(u64, u64), WireRow>>;

/// Starts the thread that asks the proxy.
pub fn start() -> std::io::Result<Rows> {
    ask::spawn_telling(
        "phoecord-member-rows",
        STALE,
        RETRY,
        fetch,
        |_, last: Option<WireRow>, now| {
            // The row was drawn without it.
            if last.unwrap_or_default() != now.unwrap_or_default() {
                crate::hooks::element_rules::refresh::want_frame();
            }
        },
    )
}

fn fetch((guild, user): (u64, u64)) -> Option<Option<WireRow>> {
    let name = crate::pipe::current_pipe_name().ok()?;
    match crate::pipe::request(&name, &Msg::MemberGet { id: 1, guild, user }).ok()? {
        Msg::MemberValue { row, .. } => Some(Some(row)),
        _ => None,
    }
}
