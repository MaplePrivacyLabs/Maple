//! Native English dictation. Only the two public model files use the network.
//! The worker owns its CPAL stream and decoder. Dropping the stop sender
//! cancels capture without committing a transcript.
use super::{MAX_RECORDING, downmix, resample, start_recording};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;
use tinyasr::{Event, Files, Models, SAMPLE_RATE, Session, Word};
use tokio::sync::watch;

struct Asset {
    name: &'static str,
    bytes: usize,
    sha256: &'static str,
}

const ENGLISH: Asset = Asset {
    name: "en-ru-uk.tzf.gz",
    bytes: 33_400_935,
    sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
};
const VAD: Asset = Asset {
    name: "silero_vad.onnx.gz",
    bytes: 1_936_861,
    sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
};

pub enum Outcome {
    Installed,
    Transcript(String),
}

pub enum Error {
    Model,
    Microphone(String),
    Cancelled,
}

impl Asset {
    fn valid(&self, data: &[u8]) -> bool {
        data.len() == self.bytes && format!("{:x}", Sha256::digest(data)) == self.sha256
    }

    async fn get(&self, installed: &mut bool) -> Result<Vec<u8>, Error> {
        let dir = dirs::cache_dir()
            .ok_or(Error::Model)?
            .join("maple-work/tinyasr");
        let path = dir.join(self.sha256);
        if let Ok(file) = std::fs::File::open(&path) {
            let mut data = Vec::new();
            if file
                .take(self.bytes as u64 + 1)
                .read_to_end(&mut data)
                .is_ok()
                && self.valid(&data)
            {
                return Ok(data);
            }
        }
        let url = format!(
            "https://raw.githubusercontent.com/dkaraush/tinyasr/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/models/{}",
            self.name
        );
        let mut response = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|_| Error::Model)?
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| Error::Model)?;
        let mut data = Vec::with_capacity(self.bytes);
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Model)? {
            if data.len() + chunk.len() > self.bytes {
                return Err(Error::Model);
            }
            data.extend_from_slice(&chunk);
        }
        if !self.valid(&data) {
            return Err(Error::Model);
        }
        std::fs::create_dir_all(&dir).map_err(|_| Error::Model)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| Error::Model)?;
        tmp.write_all(&data).map_err(|_| Error::Model)?;
        tmp.persist(path).map_err(|_| Error::Model)?;
        *installed = true;
        Ok(data)
    }
}

fn inflate(data: &[u8]) -> Result<Vec<u8>, Error> {
    // Only called on exact, hash-verified files.
    let mut output = Vec::new();
    flate2::read::GzDecoder::new(data)
        .read_to_end(&mut output)
        .map_err(|_| Error::Model)?;
    Ok(output)
}

pub async fn dictate(
    stop: Receiver<()>,
    preview: watch::Sender<Option<String>>,
) -> Result<Outcome, Error> {
    let mut installed = false;
    let asr = ENGLISH.get(&mut installed).await?;
    let vad = VAD.get(&mut installed).await?;
    if installed {
        // A slow download must never open the mic later without a fresh click.
        return Ok(Outcome::Installed);
    }
    tokio::task::spawn_blocking(move || {
        let models = Models::load(Files {
            asr: &inflate(&asr)?,
            vad: &inflate(&vad)?,
        })
        .map_err(|_| Error::Model)?;
        capture(&models, stop, preview)
    })
    .await
    .map_err(|_| Error::Model)?
}

#[derive(Default)]
struct Transcript {
    committed: String,
    partial: String,
}

fn append(text: &mut String, words: Vec<Word>) {
    for word in words {
        if !word.join && !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
}

impl Transcript {
    fn apply(&mut self, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Commit(words) => {
                    self.partial.clear();
                    append(&mut self.committed, words);
                }
                Event::Replace(words) => {
                    *self = Self::default();
                    append(&mut self.committed, words);
                }
                Event::Partial { open, tail } => {
                    self.partial.clear();
                    append(&mut self.partial, open);
                    append(&mut self.partial, tail);
                }
                Event::Language(_) | Event::Eou { .. } => {}
            }
        }
    }

    fn preview(&self) -> String {
        let text = format!("{} {}", self.committed, self.partial);
        // Let the composer wrap by measured width. Retire old text in blocks
        // so adding a word doesn't shift the start of every visible line.
        let start = text.len().saturating_sub(1024) / 512 * 512;
        text[text.ceil_char_boundary(start)..].trim().to_owned()
    }
}

fn capture(
    models: &Models,
    stop: Receiver<()>,
    preview: watch::Sender<Option<String>>,
) -> Result<Outcome, Error> {
    let mut decoder = Session::new(models, &["en"], Default::default());
    let mut transcript = Transcript::default();
    if !matches!(stop.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
        return Err(Error::Cancelled);
    }
    let recording = start_recording().map_err(Error::Microphone)?;
    let mut stream = Some(recording._stream);
    preview
        .send(Some(String::new()))
        .map_err(|_| Error::Cancelled)?;
    let started = std::time::Instant::now();
    loop {
        let done = match stop.recv_timeout(Duration::from_millis(100)) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => started.elapsed() >= MAX_RECORDING,
            Err(RecvTimeoutError::Disconnected) => return Err(Error::Cancelled),
        };
        if done {
            drop(stream.take());
        }
        let samples =
            std::mem::take(&mut *recording.samples.lock().unwrap_or_else(|e| e.into_inner()));
        let mono = downmix(&samples, recording.channels);
        let pcm = resample(&mono, recording.sample_rate, SAMPLE_RATE);
        for chunk in pcm.chunks(1600) {
            let events = decoder.push(chunk);
            if !events.is_empty() {
                transcript.apply(events);
                preview.send_if_modified(|previous| {
                    let next = Some(transcript.preview());
                    if *previous == next {
                        return false;
                    }
                    *previous = next;
                    true
                });
            }
        }
        if done {
            transcript.apply(decoder.finish());
            return Ok(Outcome::Transcript(transcript.committed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<Word> {
        text.split_whitespace()
            .map(|s| Word {
                text: s.into(),
                start: 0.,
                end: 0.,
                join: false,
            })
            .collect()
    }

    #[test]
    fn partial_revisions_never_duplicate_or_commit_speculation() {
        let mut t = Transcript::default();
        t.apply(vec![
            Event::Commit(words("Call Sarah")),
            Event::Partial {
                open: words("at"),
                tail: words("night"),
            },
        ]);
        assert_eq!(t.preview(), "Call Sarah at night");
        t.apply(vec![Event::Partial {
            open: words("at"),
            tail: words("nine"),
        }]);
        assert_eq!(t.preview(), "Call Sarah at nine");
        assert_eq!(t.committed, "Call Sarah");
        t.apply(vec![Event::Commit(words("at 9."))]);
        assert_eq!(t.preview(), "Call Sarah at 9.");
        t.apply(vec![Event::Replace(words("Call Sara at 9."))]);
        assert_eq!(t.committed, "Call Sara at 9.");
    }

    #[test]
    fn preview_bounds_do_not_truncate_final_text() {
        let mut t = Transcript::default();
        let long = "é".repeat(2000);
        t.apply(vec![Event::Commit(words(&long))]);
        assert!((1024..1536).contains(&t.preview().len()));
        assert!(long.ends_with(&t.preview()));
        assert_eq!(t.committed, long);
    }

    #[test]
    fn model_integrity_requires_size_and_digest() {
        let asset = Asset {
            name: "test",
            bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        assert!(asset.valid(b"abc"));
        assert!(!asset.valid(b"abd"));
        assert!(!asset.valid(b"ab"));
    }
}
