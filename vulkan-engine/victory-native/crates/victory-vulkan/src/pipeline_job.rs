use anyhow::Result;
use std::sync::mpsc::{Receiver, TryRecvError};

/// The queue can poll the result without waiting for the pipeline worker.
pub struct PipelineJob<T>(pub(super) Receiver<Result<T>>);
impl<T> PipelineJob<T> {
    pub fn try_ready(&self) -> Result<Option<T>> {
        match self.0.try_recv() {
            Ok(result) => result.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => anyhow::bail!("pipeline worker stopped"),
        }
    }
    pub fn wait(self) -> Result<T> {
        self.0.recv()?
    }
}
