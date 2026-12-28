//! Automatic reviews are bounded and share a single slot with manual reviews.
use crate::{AppState, drain};
use rook_core::{Config, config::SleepMode};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::sleep};

pub(crate) static RUN: Semaphore = Semaphore::const_new(1);

fn allowed(mode: SleepMode, view: &rook_core::drain::View) -> bool {
    matches!(view.phase.as_str(), "idle" | "cancelled")
        && match mode {
            SleepMode::Never => false,
            SleepMode::Idle => view.counts.quiet(),
            SleepMode::Always => true,
        }
}

pub(crate) async fn tick(state: &Arc<AppState>) -> anyhow::Result<()> {
    let Ok(_permit) = RUN.try_acquire() else { return Ok(()) };
    let modified = || std::fs::metadata(&state.config_path).and_then(|m| m.modified()).ok();
    let stamp = modified();
    if stamp.is_none() {
        return Ok(());
    }
    let config = Config::load_from(state.config_path.clone())?;
    let mode = config.memory.sleep_mode;
    if mode == SleepMode::Never || !config.memory.enabled || !allowed(mode, &drain::view(state).await) {
        return Ok(());
    }
    let Some(review) = state.rook.read().await.automatic_sleep(config)? else { return Ok(()) };
    let request = review.run();
    tokio::pin!(request);
    loop {
        if modified() != stamp || !allowed(mode, &drain::view(state).await) {
            return Ok(());
        }
        tokio::select! {
            result=&mut request=>{
                let reviewed=result?;
                if modified()==stamp && allowed(mode,&drain::view(state).await) {
                    state.rook.read().await.finish_sleep(reviewed)?;
                }
                return Ok(());
            }
            _=sleep(Duration::from_secs(2))=>{}
        }
    }
}

pub(crate) async fn run(state: Arc<AppState>) {
    let mut delay = 10;
    loop {
        sleep(Duration::from_secs(delay)).await;
        delay = match tick(&state).await {
            Ok(()) => 60,
            Err(_) => {
                tracing::warn!(
                    "Automatic memory review failed. Check sleep settings and model access. Retrying in 15 minutes."
                );
                900
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rook_core::drain::{Control, Counts};
    #[test]
    fn sleep_respects_work_and_shutdown() {
        let control = Control::default();
        let mut view = control.observe(Counts::default());
        assert!(!allowed(SleepMode::Never, &view));
        assert!(allowed(SleepMode::Idle, &view));
        for counts in [
            Counts { turns: 1, ..Default::default() },
            Counts { jobs: 1, ..Default::default() },
            Counts { managed: 1, ..Default::default() },
            Counts { unknown: 1, ..Default::default() },
        ] {
            view.counts = counts;
            assert!(!allowed(SleepMode::Idle, &view));
            assert!(allowed(SleepMode::Always, &view));
        }
        view.phase = "draining".into();
        assert!(!allowed(SleepMode::Always, &view));
    }
}
