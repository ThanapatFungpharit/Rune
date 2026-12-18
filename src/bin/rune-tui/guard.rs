//! Surviving panics off the UI thread: tokio catches a panicking task and the
//! app keeps running, so the terminal must be left alone and whatever waited
//! for that task must still hear from it.

use std::future::Future;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::AppEvent;

/// `tokio::spawn` for work the app waits on: if `task` panics, `lost` is sent
/// in place of the result it would have posted, so nothing stays "loading"
/// and the event stream is started again.
pub fn spawn(
    tx: mpsc::UnboundedSender<AppEvent>,
    lost: AppEvent,
    task: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if AssertUnwindSafe(task).catch_unwind().await.is_err() {
            let _ = tx.send(lost);
        }
    })
}

/// What a lost task reports as its error.
pub const LOST: &str = "internal error";

/// Call on the UI thread, after `ratatui::init`. A panic there ends the app:
/// every terminal mode is undone and the message printed. A panic on any
/// other thread does not, so the screen stays as it is; it is logged and
/// reported on the status line.
pub fn install_panic_hook(
    tx: mpsc::UnboundedSender<AppEvent>,
    disable_modes: impl Fn() + Send + Sync + 'static,
) {
    let ui = std::thread::current().id();
    // ratatui's hook: restores raw mode and the screen, then prints.
    let restore = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == ui {
            disable_modes();
            restore(info);
        } else {
            tracing::error!("background thread panicked: {info}");
            let _ = tx.send(AppEvent::Panicked);
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_panicking_task_still_reports_back() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        spawn(tx.clone(), AppEvent::Tick, async { panic!("boom") })
            .await
            .unwrap();
        assert!(matches!(rx.try_recv(), Ok(AppEvent::Tick)));
        // One that ends normally reports nothing extra.
        spawn(tx, AppEvent::Tick, async {}).await.unwrap();
        assert!(rx.try_recv().is_err());
    }
}
