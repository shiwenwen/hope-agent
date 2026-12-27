//! One decision per live question or approval. Dropping a receiver at the
//! deadline could lose a value successfully sent after its final Pending poll.
//! Close first, then read the one value that may already have won the race.

use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum WaitError {
    Closed,
    TimedOut,
}

pub(super) async fn wait<T>(
    mut receiver: oneshot::Receiver<T>,
    timeout_secs: u64,
) -> Result<T, WaitError> {
    if timeout_secs == 0 {
        return receiver.await.map_err(|_| WaitError::Closed);
    }
    match tokio::time::timeout(Duration::from_secs(timeout_secs), &mut receiver).await {
        Ok(result) => result.map_err(|_| WaitError::Closed),
        Err(_) => finish_deadline(&mut receiver),
    }
}

fn finish_deadline<T>(receiver: &mut oneshot::Receiver<T>) -> Result<T, WaitError> {
    // After close, no later send can succeed. A send that succeeded earlier
    // remains readable even when the timer was the first future to wake us.
    receiver.close();
    receiver.try_recv().map_err(|_| WaitError::TimedOut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask_user::QuestionReply;

    #[test]
    fn deadline_honors_an_already_delivered_response_and_rejects_a_late_one() {
        let (first, mut receiver) = oneshot::channel();
        first.send(QuestionReply::Cancelled).unwrap();
        assert!(matches!(
            finish_deadline(&mut receiver),
            Ok(QuestionReply::Cancelled)
        ));

        let (late, mut receiver) = oneshot::channel();
        assert!(matches!(
            finish_deadline(&mut receiver),
            Err(WaitError::TimedOut)
        ));
        assert!(late.send(QuestionReply::Cancelled).is_err());
    }

    #[test]
    fn simultaneous_cancel_and_deadline_always_agree_on_the_winner() {
        let (senders, receivers): (Vec<_>, Vec<_>) = (0..128).map(|_| oneshot::channel()).unzip();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let submitted = scope.spawn(|| {
                senders
                    .into_iter()
                    .map(|sender| {
                        start.wait();
                        sender.send(QuestionReply::Cancelled).is_ok()
                    })
                    .collect::<Vec<_>>()
            });
            let received = receivers
                .into_iter()
                .map(|mut receiver| {
                    start.wait();
                    matches!(finish_deadline(&mut receiver), Ok(QuestionReply::Cancelled))
                })
                .collect::<Vec<_>>();
            assert_eq!(received, submitted.join().unwrap());
        });
    }

    #[tokio::test]
    async fn a_dropped_sender_is_never_an_answer_or_an_approval() {
        for seconds in [0, 60] {
            let (sender, receiver) = oneshot::channel::<bool>();
            drop(sender);
            assert_eq!(wait(receiver, seconds).await, Err(WaitError::Closed));
        }
    }
}
