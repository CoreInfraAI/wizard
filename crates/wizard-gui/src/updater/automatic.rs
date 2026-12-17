//! One native update transaction; no frontend action is needed to advance it.
use super::UpdateState;
use crate::revision_signal::RevisionSignal;
use anyhow::Result;
use tokio::sync::Mutex;

pub(super) trait Backend: Sync {
    type Candidate: Send;
    type Download: Send;
    type Installed: Send;

    fn check(&self) -> impl Future<Output = Result<Option<Self::Candidate>>> + Send;
    fn version(candidate: &Self::Candidate) -> String;
    fn download(
        &self,
        candidate: Self::Candidate,
        state: &RevisionSignal<UpdateState>,
    ) -> impl Future<Output = Result<Self::Download>> + Send;
    /// None means the installation needs administrator authorization to continue.
    fn install(
        &self,
        download: Self::Download,
    ) -> impl Future<Output = Result<Option<Self::Installed>>> + Send;
    fn restart(&self, installed: Self::Installed) -> Result<()>;
}

pub(super) enum Trigger {
    Timer,
    Retry,
}

#[derive(Default)]
pub(super) struct Coordinator {
    cycle: Mutex<()>,
}

impl Coordinator {
    pub(super) async fn run<B: Backend>(
        &self,
        backend: &B,
        state: &RevisionSignal<UpdateState>,
        trigger: Trigger,
    ) {
        // A timer and a retry command may arrive together. Only one may check/install.
        let Ok(_cycle) = self.cycle.try_lock() else {
            return;
        };
        // A dismissed or unavailable admin dialog requires a manual retry.
        if matches!(trigger, Trigger::Timer)
            && matches!(state.current().state, UpdateState::Deferred { .. })
        {
            return;
        }
        state.notify(UpdateState::Checking);
        let mut version = None;
        let result = async {
            let Some(candidate) = backend.check().await? else {
                state.notify(UpdateState::UpToDate);
                return Ok(());
            };
            let candidate_version = B::version(&candidate);
            version = Some(candidate_version.clone());
            state.notify(UpdateState::Downloading {
                version: candidate_version.clone(),
                received: 0,
                total: None,
            });
            // Download includes signature verification, before any installation side effects.
            let download = backend.download(candidate, state).await?;
            state.notify(UpdateState::Installing {
                version: candidate_version.clone(),
            });
            let Some(installed) = backend.install(download).await? else {
                state.notify(UpdateState::Deferred {
                    version: candidate_version,
                });
                return Ok(());
            };
            backend.restart(installed)
        }
        .await;
        if let Err(error) = result {
            log::error!("automatic application update failed: {error:#}");
            state.notify(UpdateState::Failed {
                message: format!("{error:#}"),
                version,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::future::ready;
    use std::sync::Mutex as SyncMutex;

    struct TestBackend {
        fail: Option<&'static str>,
        available: bool,
        calls: SyncMutex<Vec<&'static str>>,
    }
    impl TestBackend {
        fn step(&self, name: &'static str) -> Result<()> {
            self.calls.lock().expect("calls").push(name);
            anyhow::ensure!(self.fail != Some(name), "fixture {name} failure");
            Ok(())
        }
    }
    impl Backend for TestBackend {
        type Candidate = String;
        type Download = ();
        type Installed = ();
        fn check(&self) -> impl Future<Output = Result<Option<String>>> {
            ready(
                self.step("check")
                    .map(|()| self.available.then(|| "2.0.0".into())),
            )
        }
        fn version(candidate: &String) -> String {
            candidate.clone()
        }
        fn download(
            &self,
            _: String,
            state: &RevisionSignal<UpdateState>,
        ) -> impl Future<Output = Result<()>> {
            assert!(matches!(
                state.current().state,
                UpdateState::Downloading { .. }
            ));
            ready(self.step("verify download"))
        }
        fn install(&self, (): ()) -> impl Future<Output = Result<Option<()>>> {
            ready(
                self.step("install")
                    .map(|()| (self.fail != Some("cancel")).then_some(())),
            )
        }
        fn restart(&self, (): ()) -> Result<()> {
            self.step("restart")
        }
    }

    #[tokio::test]
    async fn applies_and_restarts_without_frontend_requests() {
        let backend = TestBackend {
            fail: None,
            available: true,
            calls: SyncMutex::new(Vec::new()),
        };
        let state = RevisionSignal::new(UpdateState::Checking);
        Coordinator::default()
            .run(&backend, &state, Trigger::Timer)
            .await;
        assert_eq!(
            *backend.calls.lock().expect("calls"),
            ["check", "verify download", "install", "restart"]
        );
        assert!(matches!(
            state.current().state,
            UpdateState::Installing { .. }
        ));
    }

    #[tokio::test]
    async fn never_installs_unverified_bytes_or_restarts_after_a_failure_and_can_retry() {
        let coordinator = Coordinator::default();
        for (index, step) in ["check", "verify download", "install", "restart"]
            .into_iter()
            .enumerate()
        {
            let mut backend = TestBackend {
                fail: Some(step),
                available: true,
                calls: SyncMutex::new(Vec::new()),
            };
            let state = RevisionSignal::new(UpdateState::UpToDate);
            coordinator.run(&backend, &state, Trigger::Timer).await;
            assert_eq!(backend.calls.lock().expect("calls").len(), index + 1);
            let UpdateState::Failed { version, .. } = state.current().state else {
                panic!("expected failure")
            };
            assert_eq!(version.is_some(), step != "check");
            backend.fail = None;
            backend.calls.lock().expect("calls").clear();
            coordinator.run(&backend, &state, Trigger::Timer).await;
            assert_eq!(
                *backend.calls.lock().expect("calls"),
                ["check", "verify download", "install", "restart"]
            );
        }
    }

    #[tokio::test]
    async fn cancellation_waits_for_an_explicit_retry_and_never_restarts() {
        let coordinator = Coordinator::default();
        let mut backend = TestBackend {
            fail: Some("cancel"),
            available: true,
            calls: SyncMutex::new(Vec::new()),
        };
        let state = RevisionSignal::new(UpdateState::Checking);
        coordinator.run(&backend, &state, Trigger::Timer).await;
        assert!(matches!(
            state.current().state,
            UpdateState::Deferred { .. }
        ));
        backend.fail = None;
        coordinator.run(&backend, &state, Trigger::Timer).await;
        assert_eq!(
            *backend.calls.lock().expect("calls"),
            ["check", "verify download", "install"]
        );
        coordinator.run(&backend, &state, Trigger::Retry).await;
        assert_eq!(
            backend.calls.lock().expect("calls").last(),
            Some(&"restart")
        );
    }

    #[tokio::test]
    async fn unchanged_version_does_not_download_or_restart() {
        let backend = TestBackend {
            fail: None,
            available: false,
            calls: SyncMutex::new(Vec::new()),
        };
        let state = RevisionSignal::new(UpdateState::Checking);
        Coordinator::default()
            .run(&backend, &state, Trigger::Timer)
            .await;
        assert_eq!(*backend.calls.lock().expect("calls"), ["check"]);
        assert!(matches!(state.current().state, UpdateState::UpToDate));
    }

    #[tokio::test]
    async fn overlapping_timer_and_retry_do_not_start_a_second_transaction() {
        let coordinator = Coordinator::default();
        let backend = TestBackend {
            fail: None,
            available: true,
            calls: SyncMutex::new(Vec::new()),
        };
        let state = RevisionSignal::new(UpdateState::Installing {
            version: "2.0.0".into(),
        });
        let active = coordinator.cycle.lock().await;
        coordinator.run(&backend, &state, Trigger::Timer).await;
        assert!(backend.calls.lock().expect("calls").is_empty());
        assert_eq!(state.current().revision, 0);
        drop(active);
        coordinator.run(&backend, &state, Trigger::Timer).await;
        assert_eq!(backend.calls.lock().expect("calls").len(), 4);
    }
}
