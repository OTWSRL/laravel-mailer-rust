//! Work that somebody waits for and that isn't theirs to end: the sending of a mail with its entry in
//! the log, and what the database is asked on the way.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{Semaphore, oneshot};

/// Runs `work` to its end, whatever becomes of the request that asked for it.
///
/// The framework stops a request at its next wait once its client has gone. A mail cut there may
/// have left, and neither its entry nor its backup's turn would follow: whoever hangs up at the right
/// moment would choose which of their mails the log shows. So it runs as the application's own work
/// and the request waits for it. An orderly stop waits for it, too, as long as it waits for anything.
///
/// It runs outside any transaction of whoever asked.
pub(crate) async fn to_its_end<T, W>(work: W) -> laravel::Result<T>
where
    W: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    to_its_end_if_it_can(|_| work).await
}

/// The same for work that has to know whether it is an [`Asker`]'s to end.
pub(crate) async fn to_its_end_if_it_can<T, W, M>(work: M) -> laravel::Result<T>
where
    M: FnOnce(Asker) -> W + Send + 'static,
    W: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tell, told) = oneshot::channel();
    let work = Arc::new(Mutex::new(Some(work)));
    let take = |work: &Mutex<Option<M>>| work.lock().unwrap_or_else(PoisonError::into_inner).take();
    let mine = Arc::clone(&work);
    let begun = laravel::task::background(async move {
        let work = take(&mine);
        if let Some(work) = work {
            // Whoever asked may have left. The work is done all the same.
            let _ = tell.send(work(Asker::MayLeave).await);
        }
        Ok(())
    });
    if begun.is_err() {
        // The application is stopping, and takes no new work of its own. It still answers this
        // request, and waits for that.
        let work = take(&work);
        if let Some(work) = work {
            return Ok(work(Asker::EndsIt).await);
        }
    }

    told.await
        .map_err(|_| laravel::Error::msg("the work stopped before its end: it broke down, or the application did"))
}

/// What becomes of the work when whoever asked for it leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asker {
    /// It goes on.
    MayLeave,
    /// It ends in the middle.
    EndsIt,
}

/// A few places for questions to the database that somebody waits for no longer than they say.
///
/// To stop waiting for a statement doesn't stop the statement: the database goes on with it, and one
/// that stands behind a lock stands there with its connection until the lock is gone. So a question
/// that ran out of time is left to end by itself and keeps its place until then, and whoever comes
/// meanwhile and finds no place never asks: however many ask, no more than these few connections
/// are kept from the rest of the application.
pub(crate) struct Lane(Arc<Semaphore>);

impl Lane {
    pub(crate) fn new(places: usize) -> Self {
        Self(Arc::new(Semaphore::new(places)))
    }

    /// What `question` came to, or `None` when there was no place or no answer `within` the time.
    pub(crate) async fn ask<T, Q>(&self, within: Duration, question: Q) -> Option<T>
    where
        Q: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let end = tokio::time::Instant::now() + within;
        let place = tokio::time::timeout_at(end, Arc::clone(&self.0).acquire_owned())
            .await
            .ok()?
            .ok()?;
        let mut question = Box::pin(question);
        if let Ok(answer) = tokio::time::timeout_at(end, &mut question).await {
            return Some(answer);
        }
        // Refused while the application stops: then the connection ends with it.
        let _ = laravel::task::background(async move {
            let _place = place;
            question.await;
            Ok(())
        });

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// To stop waiting for a statement doesn't stop it, so whoever comes next has no place beside it.
    #[laravel::test]
    async fn a_question_that_is_out_of_time_keeps_its_place_until_it_ends() -> laravel::Result<()> {
        let app = laravel::Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .create();
        app.scope(async || {
            let lane = Lane::new(1);
            let (end, ended) = oneshot::channel::<()>();
            let soon = Duration::from_millis(20);
            assert_eq!(lane.ask(soon, ended).await, None, "it takes longer");
            assert_eq!(lane.ask(soon, async { 7 }).await, None, "the first still has the place");
            end.send(()).unwrap();
            assert_eq!(lane.ask(Duration::from_secs(2), async { 7 }).await, Some(7));

            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn who_finds_no_place_is_told_so_in_time_and_asks_nothing() {
        let lane = Lane::new(1);
        let held = Arc::clone(&lane.0).acquire_owned().await.unwrap();
        let asked = lane
            .ask(Duration::from_millis(20), async { panic!("nobody may ask") })
            .await;
        assert_eq!(asked, None::<()>);
        drop(held);
        assert_eq!(lane.ask(Duration::from_millis(20), async { 7 }).await, Some(7));
        assert_eq!(lane.0.available_permits(), 1, "the place is free again");
    }
}
