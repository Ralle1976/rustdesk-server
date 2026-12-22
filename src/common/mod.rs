// hbbs and hbbr each declare this module from their own crate root and use a
// different subset of it, so an item that is dead in one of them is expected.
#![allow(dead_code, unused_imports)]

use hbb_common::anyhow::Result;
use std::time::{Instant, SystemTime};

mod addr;
mod args;
mod keys;
mod listen;
mod updates;
mod ws;

pub(crate) use addr::{get_servers, test_if_valid_server};
pub use args::{get_arg, get_arg_opt, get_arg_or, init_args, set_arg};
pub use keys::gen_sk;
pub use listen::{accept_or_pending, console_addr, listen_console, listen_tcp, parse_bind_address};
pub use updates::check_software_update;
pub use ws::{handshake_timeout_ms, load_from_env, Liveness};

pub(crate) fn get_expired_time() -> Instant {
    let now = Instant::now();
    now.checked_sub(std::time::Duration::from_secs(3600))
        .unwrap_or(now)
}

#[inline]
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|x| x.as_secs())
        .unwrap_or_default()
}

#[cfg(unix)]
pub async fn listen_signal() -> Result<()> {
    use hbb_common::log;
    use hbb_common::tokio;
    use hbb_common::tokio::signal::unix::{signal, SignalKind};

    tokio::spawn(async {
        let mut s = signal(SignalKind::terminate())?;
        let terminate = s.recv();
        let mut s = signal(SignalKind::interrupt())?;
        let interrupt = s.recv();
        let mut s = signal(SignalKind::quit())?;
        let quit = s.recv();

        tokio::select! {
            _ = terminate => {
                log::info!("signal terminate");
            }
            _ = interrupt => {
                log::info!("signal interrupt");
            }
            _ = quit => {
                log::info!("signal quit");
            }
        }
        Ok(())
    })
    .await?
}

#[cfg(not(unix))]
pub async fn listen_signal() -> Result<()> {
    let () = std::future::pending().await;
    unreachable!();
}
