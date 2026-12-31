use crate::errors::{BaegunError, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shared cancellation flag passed through conversion stages.
#[derive(Debug, Clone)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

pub(crate) fn cancelled_error() -> BaegunError {
    BaegunError::internal("Conversion cancelled.")
}

pub(crate) fn check_cancel(token: &CancelToken) -> Result<()> {
    if token.is_cancelled() {
        return Err(cancelled_error());
    }
    Ok(())
}

/// Waits up to `duration`, returning false as soon as cancellation is requested.
pub(crate) fn sleep_interruptible(duration: Duration, token: &CancelToken) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if token.is_cancelled() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

#[cfg(test)]
mod tests {
    use super::{sleep_interruptible, CancelToken};
    use std::time::{Duration, Instant};

    #[test]
    fn cancellation_is_shared_between_clones() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(!clone.is_cancelled());
        token.cancel();
        assert!(clone.is_cancelled());
    }

    #[test]
    fn interruptible_sleep_returns_early_after_cancel() {
        let token = CancelToken::new();
        let canceller = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            canceller.cancel();
        });

        let started = Instant::now();
        let completed = sleep_interruptible(Duration::from_secs(5), &token);
        assert!(!completed);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn interruptible_sleep_completes_without_cancel() {
        let token = CancelToken::new();
        assert!(sleep_interruptible(Duration::from_millis(30), &token));
    }
}
