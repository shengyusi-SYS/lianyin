use std::future::Future;
use std::time::Duration;

const DEFAULT_ACTIVATION_STEP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub(crate) struct StartupDeadline {
    step_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartupStepTimedOut {
    step: &'static str,
    timeout: Duration,
}

impl StartupDeadline {
    pub(crate) fn activation_default() -> Self {
        Self {
            step_timeout: DEFAULT_ACTIVATION_STEP_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_duration(step_timeout: Duration) -> Self {
        Self { step_timeout }
    }

    pub(crate) async fn run_step<T, Fut>(self, step: &'static str, future: Fut) -> Result<T, StartupStepTimedOut>
    where
        Fut: Future<Output = T>,
    {
        tokio::time::timeout(self.step_timeout, future)
            .await
            .map_err(|_| StartupStepTimedOut {
                step,
                timeout: self.step_timeout,
            })
    }
}

impl StartupStepTimedOut {
    pub(crate) fn message(&self) -> String {
        format!("{} timed out after {:?}", self.step, self.timeout)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::StartupDeadline;

    #[tokio::test]
    async fn startup_deadline_reports_step_timeout() {
        let deadline = StartupDeadline::from_duration(Duration::from_millis(1));
        let result = deadline
            .run_step("test startup step", async {
                tokio::time::sleep(Duration::from_millis(25)).await;
            })
            .await;

        let Err(error) = result else {
            panic!("startup step should time out");
        };

        assert_eq!(error.message(), "test startup step timed out after 1ms");
    }
}
