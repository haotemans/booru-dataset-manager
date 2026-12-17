//! One local session, bounded stdout writes and bounded JSON replies.
//! A dedicated application host owns and drains both standard pipes. There
//! is no shell, socket, inherited child environment or user-supplied program.
use bdm_infrastructure::agent::service::ServiceImage;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    io::{self, BufRead, Read, Write},
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    time::Duration,
};

const MAX_REPLY: u64 = 2 * 1024 * 1024;
pub(super) type Frame = (Vec<u8>, Option<ServiceImage>);

pub(super) struct Pipe {
    incoming: Receiver<Vec<u8>>,
    outgoing: SyncSender<Frame>,
    written: Receiver<()>,
}

impl Pipe {
    pub(super) fn new() -> Self {
        let (tx, incoming) = sync_channel(1);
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
                    || tx.send(buf).is_err()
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

    pub(super) fn read<T: DeserializeOwned>(&self, timeout: Duration) -> Result<T, &'static str> {
        let bytes = self.incoming.recv_timeout(timeout).map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => "host_timeout",
            std::sync::mpsc::RecvTimeoutError::Disconnected => "host_disconnected",
        })?;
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
