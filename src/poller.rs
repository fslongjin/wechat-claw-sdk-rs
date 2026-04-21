use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::error::{Error, Result};

pub const SESSION_EXPIRED_ERRCODE: i32 = -14;

#[derive(Debug, Clone)]
pub struct PollLoopConfig {
    pub default_long_poll_timeout: Duration,
    pub retry_delay: Duration,
    pub backoff_delay: Duration,
    pub max_consecutive_failures: usize,
}

impl Default for PollLoopConfig {
    fn default() -> Self {
        Self {
            default_long_poll_timeout: Duration::from_secs(35),
            retry_delay: Duration::from_secs(2),
            backoff_delay: Duration::from_secs(30),
            max_consecutive_failures: 3,
        }
    }
}

#[derive(Debug)]
pub struct SessionPauseRegistry {
    pause_duration: Duration,
    paused_until: Mutex<HashMap<String, Instant>>,
}

impl SessionPauseRegistry {
    pub fn new(pause_duration: Duration) -> Self {
        Self {
            pause_duration,
            paused_until: Mutex::new(HashMap::new()),
        }
    }

    pub fn pause_duration(&self) -> Duration {
        self.pause_duration
    }

    pub fn pause(&self, account_id: &str) {
        self.paused_until
            .lock()
            .insert(account_id.to_string(), Instant::now() + self.pause_duration);
    }

    pub fn remaining(&self, account_id: &str) -> Option<Duration> {
        let mut paused = self.paused_until.lock();
        let Some(until) = paused.get(account_id).copied() else {
            return None;
        };
        let now = Instant::now();
        if until <= now {
            paused.remove(account_id);
            return None;
        }
        Some(until - now)
    }

    pub fn assert_active(&self, account_id: &str) -> Result<()> {
        if let Some(remaining) = self.remaining(account_id) {
            return Err(Error::SessionPaused {
                account_id: account_id.to_string(),
                remaining,
            });
        }
        Ok(())
    }

    pub fn reset(&self, account_id: &str) {
        self.paused_until.lock().remove(account_id);
    }
}

impl Default for SessionPauseRegistry {
    fn default() -> Self {
        Self::new(Duration::from_secs(60 * 60))
    }
}
