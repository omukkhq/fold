use std::sync::{Arc, Mutex};

use tokio::sync::OnceCell;

use crate::support::lock;

/// One costly read that many callers ask for at the same moment, such as every open tab after one event. The callers that come while a read runs share the next one, so any number of them at once costs at most two reads. A caller only gets a value whose read started after its call, because it calls after an event and must see that event's change; no value is kept once its callers have it.
pub(crate) struct SharedRead<V> {
    /// The read that did not start yet, which each new caller joins.
    next: Mutex<Option<Arc<OnceCell<V>>>>,
    /// Held while a read runs, so the callers that come meanwhile gather in `next`.
    turn: tokio::sync::Mutex<()>,
}

impl<V> Default for SharedRead<V> {
    fn default() -> Self {
        Self {
            next: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        }
    }
}

impl<V: Clone> SharedRead<V> {
    /// The value of one run of `read` that starts after this call. The caller that runs it runs it in its own future; when that future is dropped, the next caller that waits runs its own `read` instead.
    pub(crate) async fn read<F>(&self, read: impl FnOnce() -> F) -> V
    where
        F: Future<Output = V>,
    {
        let joined = Arc::clone(lock(&self.next).get_or_insert_default());
        let run = async || {
            let _turn = self.turn.lock().await;
            self.close_to_callers(&joined);
            read().await
        };
        joined.get_or_init(run).await.clone()
    }

    /// Ends the joining of `started` before its read takes its first look, because a caller that comes later can know of a change the read misses. A read that runs again after its caller went is closed already, and `next` can then hold a later one.
    fn close_to_callers(&self, started: &Arc<OnceCell<V>>) {
        let mut next = lock(&self.next);
        if next.as_ref().is_some_and(|next| Arc::ptr_eq(next, started)) {
            *next = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::pin::Pin;
    use std::task::Poll;

    use tokio::sync::Semaphore;

    use super::*;

    type Answer = Result<u32, &'static str>;
    type Call<'a> = Pin<Box<dyn Future<Output = Answer> + 'a>>;

    /// A stored value whose every read takes its look at once and then waits for a permit of `gate` before it answers.
    struct Source {
        shared: SharedRead<Answer>,
        stored: Cell<Answer>,
        reads: Cell<u32>,
        gate: Semaphore,
    }

    impl Source {
        fn new() -> Self {
            Self {
                shared: SharedRead::default(),
                stored: Cell::new(Ok(0)),
                reads: Cell::new(0),
                gate: Semaphore::new(0),
            }
        }

        fn call(&self) -> Call<'_> {
            Box::pin(self.shared.read(async || {
                self.reads.set(self.reads.get() + 1);
                let seen = self.stored.get();
                self.gate.acquire().await.unwrap().forget();
                seen
            }))
        }

        /// A call that got as far as it can without another permit.
        async fn waiting_call(&self) -> Call<'_> {
            let mut call = self.call();
            assert_eq!(polled(&mut call).await, Poll::Pending);
            call
        }
    }

    async fn polled(call: &mut Call<'_>) -> Poll<Answer> {
        std::future::poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await
    }

    #[tokio::test]
    async fn callers_during_a_read_share_the_next_one_and_see_the_change_before_their_call() {
        let source = Source::new();
        let older = source.waiting_call().await;
        source.stored.set(Ok(1));
        let mut later = Vec::new();
        for _ in 0..8 {
            later.push(source.waiting_call().await);
        }
        assert_eq!(
            source.reads.get(),
            1,
            "the later callers wait for their turn"
        );
        source.gate.add_permits(2);
        assert_eq!(older.await, Ok(0));
        for call in later {
            assert_eq!(call.await, Ok(1));
        }
        assert_eq!(source.reads.get(), 2);
        source.stored.set(Ok(2));
        source.gate.add_permits(1);
        assert_eq!(source.call().await, Ok(2), "no value outlives its callers");
    }

    #[tokio::test]
    async fn a_caller_that_goes_before_its_read_starts_leaves_the_read_to_the_others() {
        let source = Source::new();
        let older = source.waiting_call().await;
        let first = source.waiting_call().await;
        let second = source.waiting_call().await;
        let third = source.waiting_call().await;
        drop(first);
        source.gate.add_permits(2);
        assert_eq!(older.await, Ok(0));
        assert_eq!(second.await, Ok(0));
        assert_eq!(third.await, Ok(0));
        assert_eq!(source.reads.get(), 2);
    }

    #[tokio::test]
    async fn a_caller_that_goes_during_its_read_leaves_a_new_read_to_the_others() {
        let source = Source::new();
        let older = source.waiting_call().await;
        let mut first = source.waiting_call().await;
        let second = source.waiting_call().await;
        source.gate.add_permits(1);
        assert_eq!(older.await, Ok(0));
        assert_eq!(polled(&mut first).await, Poll::Pending);
        assert_eq!(source.reads.get(), 2, "the read of `first` runs");
        source.stored.set(Ok(1));
        let latest = source.waiting_call().await;
        drop(first);
        source.gate.add_permits(2);
        let (second, latest) = tokio::join!(second, latest);
        assert_eq!((second, latest), (Ok(1), Ok(1)));
    }

    #[tokio::test]
    async fn an_error_reaches_every_caller_of_its_read_and_no_later_one() {
        let source = Source::new();
        let older = source.waiting_call().await;
        source.stored.set(Err("no store"));
        let first = source.waiting_call().await;
        let second = source.waiting_call().await;
        source.gate.add_permits(3);
        assert_eq!(older.await, Ok(0));
        assert_eq!(first.await, Err("no store"));
        assert_eq!(second.await, Err("no store"));
        source.stored.set(Ok(3));
        assert_eq!(source.call().await, Ok(3));
    }
}
