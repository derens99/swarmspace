//! Best-effort mail notifications for runners that opt in over a local socket.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

const HELLO: &[u8] = b"SWARM-MAIL/1\n";
const IO_DEADLINE: Duration = Duration::from_secs(2);

pub(crate) struct Delivery {
    stream: UnixStream,
    hello_bytes: usize,
    ready: bool,
    deadline: Option<Instant>,
    // Local to this attempt. Only the mailbox's explicit ack changes unread state.
    notified: u64,
}

impl Delivery {
    pub(crate) fn open() -> io::Result<(Self, UnixStream)> {
        let (stream, adapter) = UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        Ok((
            Self {
                stream,
                hello_bytes: 0,
                ready: false,
                deadline: None,
                notified: 0,
            },
            adapter,
        ))
    }

    /// At most one read and one frame write per worker tick. A transport
    /// error ends live delivery for this attempt.
    pub(crate) fn poll(
        &mut self,
        now: Instant,
        next_unread: impl FnOnce(u64) -> Option<u64>,
    ) -> io::Result<()> {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if !self.ready {
            self.deadline.get_or_insert(now + IO_DEADLINE);
            if self.hello_bytes < HELLO.len() {
                let remaining = &HELLO[self.hello_bytes..];
                let mut input = [0; HELLO.len()];
                match self.stream.read(&mut input[..remaining.len()]) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(n) if input[..n] == remaining[..n] => self.hello_bytes += n,
                    Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                    Err(error) => return Err(error),
                }
                if self.hello_bytes < HELLO.len() {
                    return Ok(());
                }
            }
            self.ready = send(&mut self.stream, HELLO)?;
            if self.ready {
                self.deadline = None;
            }
            return Ok(());
        }
        match self.stream.read(&mut [0]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        if let Some(id) = next_unread(self.notified) {
            let mut frame = [1; 9];
            frame[1..].copy_from_slice(&id.to_be_bytes());
            if send(&mut self.stream, &frame)? {
                self.notified = id;
                self.deadline = None;
            } else {
                self.deadline.get_or_insert(now + IO_DEADLINE);
            }
        } else {
            self.deadline = None;
        }
        Ok(())
    }
}

fn send(stream: &mut UnixStream, frame: &[u8]) -> io::Result<bool> {
    match stream.write(frame) {
        Ok(n) if n == frame.len() => Ok(true),
        Ok(_) => Err(io::ErrorKind::WriteZero.into()),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_adapter_times_out_without_reading_mail() {
        let (mut delivery, _adapter) = Delivery::open().unwrap();
        let now = Instant::now();
        delivery
            .poll(now, |_| panic!("runner has not opted in"))
            .unwrap();
        let error = delivery
            .poll(now + IO_DEADLINE, |_| panic!("runner has not opted in"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn broken_pipe_leaves_notification_cursor_for_retry() {
        let (mut delivery, _adapter) = Delivery::open().unwrap();
        let writer = delivery.stream.try_clone().unwrap();
        delivery.hello_bytes = HELLO.len();
        delivery.ready = true;
        delivery.notified = 5;
        let error = delivery
            .poll(Instant::now(), |_| {
                // Shutting down the peer can race a successful buffered
                // write on macOS. Force EPIPE on the actual writer after
                // the liveness read, keeping the reader open throughout.
                writer.shutdown(std::net::Shutdown::Write).unwrap();
                Some(7)
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(delivery.notified, 5);
    }
}
