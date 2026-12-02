use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use super::{Block, Decoder, Encoded, Failure, Processing, Stream, ogg_encoder};

pub(super) const MAX_WORKERS: usize = 4;
const QUEUE_CAPACITY: usize = 1;

pub(super) enum Work {
    Decode(usize, Decoder),
    Encode(Stream, Block, f32),
    Finish(Stream),
}

pub(super) enum Reply {
    Decoded(usize, Option<Decoder>, Block),
    Written,
    Finished(usize, std::fs::File),
}

#[derive(Debug)]
pub(super) struct Halted;

#[derive(Default)]
pub(super) struct Stop {
    flag: AtomicBool,
    cause: Mutex<Option<Failure>>,
}

impl Stop {
    pub fn stopped(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    pub fn fail(&self, cause: Failure) -> Halted {
        let mut first = self.cause.lock().unwrap();
        if first.is_none() {
            *first = Some(cause);
            self.flag.store(true, Ordering::Release);
        }
        Halted
    }

    fn disconnected(&self) -> Halted {
        self.fail(Failure::Worker("a stem worker disconnected".into()))
    }
}

pub(super) struct Pool<'a> {
    requests: Vec<SyncSender<(usize, Work)>>,
    replies: Receiver<(usize, Reply)>,
    stop: &'a Stop,
    processing: &'a Processing<'a>,
}

impl Pool<'_> {
    pub fn width(&self) -> usize {
        self.requests.len()
    }

    pub fn batch(
        &self,
        jobs: impl IntoIterator<Item = (usize, Work)>,
    ) -> Result<Vec<Reply>, Halted> {
        let mut replies = Vec::new();
        let mut lanes = [false; MAX_WORKERS];
        for (lane, job) in jobs {
            // At most one request per worker can be in flight, even if the reply queue fills.
            assert!(!std::mem::replace(&mut lanes[lane], true));
            if self.stop.stopped() {
                return Err(Halted);
            }
            self.requests[lane]
                .send((replies.len(), job))
                .map_err(|_| self.stop.disconnected())?;
            replies.push(None);
        }
        for _ in 0..replies.len() {
            if (self.processing.cancelled)() {
                return Err(self.stop.fail(Failure::Cancelled));
            }
            let (index, reply) = self.replies.recv().map_err(|_| self.stop.disconnected())?;
            if self.stop.stopped() {
                return Err(Halted);
            }
            replies[index] = Some(reply);
        }
        Ok(replies.into_iter().map(Option::unwrap).collect())
    }

    pub fn check_cancelled(&self) -> Result<(), Halted> {
        if (self.processing.cancelled)() {
            return Err(self.stop.fail(Failure::Cancelled));
        }
        Ok(())
    }
}

struct Worker<'a> {
    encoders: BTreeMap<usize, vorbis_rs::VorbisEncoder<Encoded<'a>>>,
    rate: u32,
    scratch: &'a Path,
    total: &'a Mutex<usize>,
    stop: &'a Stop,
    #[cfg(test)]
    fault: Option<super::Fault>,
}

impl<'a> Worker<'a> {
    fn encoder(&self, stream: Stream) -> Result<vorbis_rs::VorbisEncoder<Encoded<'a>>, Failure> {
        let file = tempfile::tempfile_in(self.scratch).map_err(Failure::write)?;
        let sink = Encoded {
            file,
            total: self.total,
            stop: self.stop,
            #[cfg(test)]
            write: self
                .fault
                .filter(|_| stream.id == 3)
                .and_then(super::Fault::writer),
        };
        ogg_encoder(self.rate, stream.channels, sink).map_err(Failure::Encode)
    }

    fn execute(&mut self, job: Work) -> Result<Reply, Failure> {
        match job {
            Work::Decode(index, decoder) => {
                let (decoder, block) = decoder
                    .read_block(self.stop)
                    .map_err(|error| Failure::Decode(index, error))?;
                Ok(Reply::Decoded(index, decoder, block))
            }
            Work::Encode(stream, mut block, gain) => {
                if block.frames() == 0 {
                    return Ok(Reply::Written);
                }
                #[cfg(test)]
                if stream.id == 3 && self.fault == Some(super::Fault::Encode) {
                    return Err(Failure::Encode("injected encoder failure".into()));
                }
                if !self.encoders.contains_key(&stream.id) {
                    let encoder = self.encoder(stream)?;
                    self.encoders.insert(stream.id, encoder);
                }
                block
                    .channels
                    .iter_mut()
                    .flatten()
                    .for_each(|sample| *sample *= gain);
                self.encoders
                    .get_mut(&stream.id)
                    .unwrap()
                    .encode_audio_block(&block.channels[..stream.channels])
                    .map_err(|error| Failure::Encode(error.to_string()))?;
                Ok(Reply::Written)
            }
            Work::Finish(stream) => {
                use std::io::Seek;

                let encoder = match self.encoders.remove(&stream.id) {
                    Some(encoder) => encoder,
                    None => self.encoder(stream)?,
                };
                let mut file = encoder
                    .finish()
                    .map_err(|error| Failure::Encode(error.to_string()))?
                    .file;
                file.rewind().map_err(Failure::write)?;
                Ok(Reply::Finished(stream.id, file))
            }
        }
    }

    fn serve(mut self, requests: Receiver<(usize, Work)>, replies: SyncSender<(usize, Reply)>) {
        while let Ok((index, job)) = requests.recv() {
            if self.stop.stopped() {
                break;
            }
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.execute(job)));
            let (reply, failed) = match result {
                Ok(Ok(reply)) => (reply, false),
                Ok(Err(cause)) => {
                    self.stop.fail(cause);
                    (Reply::Written, true)
                }
                Err(_) => {
                    self.stop
                        .fail(Failure::Worker("a stem worker panicked".into()));
                    (Reply::Written, true)
                }
            };
            if replies.send((index, reply)).is_err() || failed {
                break;
            }
        }
    }
}

pub(super) fn run<T>(
    rate: u32,
    scratch: &Path,
    processing: &Processing<'_>,
    work: impl FnOnce(&Pool<'_>) -> Result<T, Halted>,
) -> Result<T, Failure> {
    let stop = Stop::default();
    let total = Mutex::new(0);
    let result = std::thread::scope(|scope| {
        let (send_reply, replies) = sync_channel(QUEUE_CAPACITY);
        let mut pool = Pool {
            requests: Vec::new(),
            replies,
            stop: &stop,
            processing,
        };
        for _ in 0..processing.workers.get() {
            let (send, receive) = sync_channel(QUEUE_CAPACITY);
            let (total, stop) = (&total, &stop);
            #[cfg(test)]
            let fault = processing.fault;
            let reply = send_reply.clone();
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    Worker {
                        encoders: BTreeMap::new(),
                        rate,
                        scratch,
                        total,
                        stop,
                        #[cfg(test)]
                        fault,
                    }
                    .serve(receive, reply);
                })
                .map_err(|error: io::Error| stop.fail(Failure::Worker(error.to_string())))?;
            pool.requests.push(send);
        }
        drop(send_reply);
        let result = work(&pool);
        // Close both directions before the scope joins workers, including blocked reply senders.
        drop(pool);
        result
    });
    let cause = stop.cause.into_inner().unwrap();
    match cause {
        Some(cause) => Err(cause),
        None => Ok(result.expect("a halted pool records its cause")),
    }
}
