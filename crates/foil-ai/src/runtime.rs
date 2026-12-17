use std::{future::Future, pin::Pin, sync::Arc, thread};

use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::provider::{Action, ProviderError, ProviderId};

const CAPACITY: usize = 32;
type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Clone)]
pub(crate) struct Runtime {
    tx: mpsc::Sender<Job>,
    slots: Arc<Semaphore>,
}

impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(4)
            .build()?;
        let (tx, mut rx) = mpsc::channel::<Job>(CAPACITY);
        thread::Builder::new()
            .name("foil-models".into())
            .spawn(move || {
                runtime.block_on(async {
                    let mut jobs = tokio::task::JoinSet::new();
                    loop {
                        tokio::select! {
                            Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
                            job = rx.recv() => match job {
                                Some(job) => { jobs.spawn(job); }
                                None => break,
                            }
                        }
                    }
                    // Registry drop cancels connection tokens. Let protocol cleanup run.
                    while jobs.join_next().await.is_some() {}
                });
            })?;
        Ok(Self {
            tx,
            slots: Arc::new(Semaphore::new(CAPACITY)),
        })
    }

    pub fn dispatch<T: Send + 'static>(
        &self,
        provider: ProviderId,
        work: impl Future<Output = Result<T, ProviderError>> + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<T, ProviderError>>, ProviderError> {
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderError::new(provider, Action::Busy))?;
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Box::pin(async move {
                drop(tx.send(work.await));
                drop(slot);
            }))
            .map_err(|error| {
                let action = if matches!(error, mpsc::error::TrySendError::Full(_)) {
                    Action::Busy
                } else {
                    Action::RuntimeUnavailable
                };
                ProviderError::new(provider, action)
            })?;
        Ok(rx)
    }
}

pub(crate) async fn receive<T>(
    provider: ProviderId,
    rx: oneshot::Receiver<Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    rx.await
        .map_err(|_| ProviderError::new(provider, Action::RuntimeUnavailable))?
}
