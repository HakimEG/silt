//! Work too long for the core's turn, such as copying a large file, handed
//! to a blocking thread. Its result comes back to the core as an event, so
//! the core answers everything else meanwhile, and applies the result in a
//! turn of its own.

use crate::core::{Core, Event};

/// A finished job's result, for the core to apply.
pub(crate) enum Done {
    /// A large file was written into a checkout, or left alone.
    Written(crate::large_writes::Written),
    /// A file over the record limit was read to record it.
    Recorded(Box<crate::record::Read>),
}

impl Core {
    /// Runs `job` on a blocking thread, and gives its result, made into a
    /// [`Done`] by `done`, back to the core as [`Event::Done`]. A job that
    /// panicked gives `None`.
    pub(crate) fn off_core<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(Option<T>) -> Done + Send + 'static,
    ) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(job).await.ok();
            let _ = events.send(Event::Done(Box::new(done(result))));
        });
    }

    /// Applies a job's result.
    pub(crate) async fn done(&mut self, done: Done) {
        match done {
            Done::Written(written) => self.written(written).await,
            Done::Recorded(read) => self.recorded(*read).await,
        }
    }
}
