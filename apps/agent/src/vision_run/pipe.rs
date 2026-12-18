//! One local session, bounded stdout writes and bounded JSON replies.
//! A dedicated application host owns and drains both standard pipes. There
//! is no shell, socket, inherited child environment or user-supplied program.
use bdm_infrastructure::agent::service::ServiceImage;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    io::{self, BufRead, Read, Write},
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    time::{Duration, Instant},
};

const MAX_REPLY: u64 = 2 * 1024 * 1024;
pub(super) type Frame = (Vec<u8>, Option<ServiceImage>);

pub(super) struct Pipe {
    incoming: Receiver<(Instant, Vec<u8>)>,
    outgoing: SyncSender<Frame>,
    written: Receiver<()>,
}

impl Pipe {
    pub(super) fn new(workers: usize) -> Self {
        // Bounded by the validated 1..=8 worker limit. The stdin reader can
        // observe a complete reply from every in-flight worker during a write.
        let (tx, incoming) = sync_channel(workers);
        std::thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            loop {
                let mut buf = Vec::new();
                if stdin
                    .by_ref()
                    .take(MAX_REPLY + 1)
                    .read_until(b'\n', &mut buf)
                    .is_err()
                    || buf.len() as u64 > MAX_REPLY
                    || !buf.ends_with(b"\n")
                    || tx.send((Instant::now(), buf)).is_err()
                {
                    return;
                }
            }
        });
        let (outgoing, frames) = sync_channel::<Frame>(1);
        let (ack, written) = sync_channel(1);
        std::thread::spawn(move || {
            for (header, image) in frames {
                {
                    let mut stdout = io::stdout().lock();
                    if stdout.write_all(&header).is_err()
                        || image.is_some_and(|i| stdout.write_all(&i.bytes).is_err())
                        || stdout.flush().is_err()
                    {
                        return;
                    }
                }
                if ack.send(()).is_err() {
                    return;
                }
            }
        });
        Self {
            incoming,
            outgoing,
            written,
        }
    }

    pub(super) fn read_until<T: DeserializeOwned>(
        &self,
        deadline: Instant,
    ) -> Result<T, &'static str> {
        let timeout = deadline.saturating_duration_since(Instant::now());
        let (arrived, bytes) = self.incoming.recv_timeout(timeout).map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => "host_timeout",
            std::sync::mpsc::RecvTimeoutError::Disconnected => "host_disconnected",
        })?;
        // recv_timeout(0) still drains a queued reply. Charge the host for
        // complete-frame arrival, not the bridge's subsequent SQLite/CPU work.
        if arrived > deadline {
            return Err("host_timeout");
        }
        serde_json::from_slice(&bytes).map_err(|_| "invalid_host_response")
    }

    pub(super) fn write(
        &self,
        header: Value,
        image: Option<ServiceImage>,
    ) -> Result<(), &'static str> {
        self.write_encoded(Self::encode(header, image)?.1)
    }

    pub(super) fn encode(
        value: Value,
        image: Option<ServiceImage>,
    ) -> Result<(Value, Frame), &'static str> {
        let mut header = serde_json::to_vec(&value).map_err(|_| "invalid_header")?;
        header.push(b'\n');
        if header.len() as u64 > MAX_REPLY
            || image
                .as_ref()
                .is_some_and(|i| i.bytes.len() > 8 * 1024 * 1024)
        {
            return Err("frame_too_large");
        }
        Ok((value, (header, image)))
    }

    pub(super) fn write_encoded(&self, frame: Frame) -> Result<(), &'static str> {
        self.outgoing
            .try_send(frame)
            .map_err(|_| "pipe_write_error")?;
        self.written
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| "pipe_write_error")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_frame_deadline_uses_complete_input_not_consumer_scheduling() {
        // Simulate a worker busy with a local preview or SQLite write.
        // No sleeps, system clock changes, or test-only production switches.
        let now = Instant::now();
        let deadline = now - Duration::from_millis(1);
        let (tx, incoming) = sync_channel(2);
        let (outgoing, _) = sync_channel(1);
        let (_, written) = sync_channel(1);
        let pipe = Pipe {
            incoming,
            outgoing,
            written,
        };
        tx.send((deadline, b"1".to_vec())).unwrap();
        tx.send((now, b"2".to_vec())).unwrap();
        assert_eq!(pipe.read_until::<u32>(deadline), Ok(1));
        assert_eq!(pipe.read_until::<u32>(deadline), Err("host_timeout"));
        assert_eq!(pipe.read_until::<u32>(deadline), Err("host_timeout"));
    }
}
