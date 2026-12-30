//! Native on-device dictation. Only public model downloads use the network.
//! The worker owns its CPAL stream and decoder. Dropping the stop sender
//! cancels capture without committing a transcript.
use super::{MAX_RECORDING, downmix, start_recording};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;
use tinyasr::{Event, Files, Models, SAMPLE_RATE, Session, Word};
use tokio::sync::{Mutex, watch};
pub mod catalog;
use catalog::Language;

struct Asset {
    name: &'static str,
    bytes: usize,
    sha256: &'static str,
}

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

#[derive(Clone)]
pub enum Progress {
    Preparing,
    Downloading,
    Listening(String),
}

fn failure(stage: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    move |error| {
        log::warn!("TinyASR {stage}: {}", error.kind());
        Error::Model
    }
}

fn network_error(error: reqwest::Error) -> Error {
    // Never include URLs, proxy settings or request data in diagnostics.
    log::warn!(
        "TinyASR download failed (status {:?}, connection {}, timeout {}, body {})",
        error.status(),
        error.is_connect(),
        error.is_timeout(),
        error.is_body()
    );
    Error::Model
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(job).await.map_err(|_| {
        log::warn!("TinyASR worker failed");
        Error::Model
    })?
}

impl Asset {
    fn valid(&self, data: &[u8]) -> bool {
        data.len() == self.bytes && format!("{:x}", Sha256::digest(data)) == self.sha256
    }

    async fn get(
        &'static self,
        client: &reqwest::Client,
        progress: &watch::Sender<Progress>,
        installed: &mut bool,
    ) -> Result<Vec<u8>, Error> {
        let (path, cached) = blocking(move || {
            let path = dirs::cache_dir()
                .ok_or_else(|| {
                    log::warn!("TinyASR cache directory unavailable");
                    Error::Model
                })?
                .join("maple-work/tinyasr")
                .join(self.sha256);
            let mut data = Vec::new();
            match std::fs::File::open(&path)
                .and_then(|file| file.take(self.bytes as u64 + 1).read_to_end(&mut data))
            {
                Ok(_) if self.valid(&data) => return Ok((path, Some(data))),
                Ok(_) => log::warn!("TinyASR cached {} failed integrity check", self.name),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => log::warn!("TinyASR cache read: {}", e.kind()),
            }
            Ok((path, None))
        })
        .await?;
        if let Some(data) = cached {
            return Ok(data);
        }
        progress
            .send(Progress::Downloading)
            .map_err(|_| Error::Cancelled)?;
        let url = format!(
            "https://raw.githubusercontent.com/dkaraush/tinyasr/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/models/{}",
            self.name
        );
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(network_error)?;
        let mut data = Vec::with_capacity(self.bytes);
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if chunk.len() > self.bytes - data.len() {
                log::warn!("TinyASR {} exceeded pinned size", self.name);
                return Err(Error::Model);
            }
            data.extend_from_slice(&chunk);
        }
        *installed = true;
        blocking(move || {
            if !self.valid(&data) {
                log::warn!("TinyASR downloaded {} failed integrity check", self.name);
                return Err(Error::Model);
            }
            let dir = path.parent().expect("cache file has a parent");
            std::fs::create_dir_all(dir).map_err(failure("cache directory"))?;
            let mut tmp =
                tempfile::NamedTempFile::new_in(dir).map_err(failure("temporary file"))?;
            tmp.write_all(&data).map_err(failure("cache write"))?;
            tmp.persist(path)
                .map_err(|e| failure("cache persist")(e.error))?;
            Ok(data)
        })
        .await
    }
}

fn inflate(data: Vec<u8>) -> Result<Vec<u8>, Error> {
    let mut output = Vec::new();
    flate2::read::GzDecoder::new(data.as_slice())
        .read_to_end(&mut output)
        .map_err(failure("inflate"))?;
    Ok(output)
}

// Hold one loaded pack, never the per-recording audio or decoder. A running
// session retains its own reference if Settings switches packs mid-sentence.
struct Loaded {
    sha256: &'static str,
    models: Arc<Models>,
}
static MODELS: Mutex<Option<Loaded>> = Mutex::const_new(None);

async fn prepare(
    language: Language,
    progress: &watch::Sender<Progress>,
) -> Result<(Arc<Models>, bool), Error> {
    let mut installed = false;
    // Serialize cache fills from Settings and the mic. A click that had to
    // wait for another download must not unexpectedly open a mic later.
    let mut cache = match MODELS.try_lock() {
        Ok(cache) => cache,
        Err(_) => {
            progress
                .send(Progress::Downloading)
                .map_err(|_| Error::Cancelled)?;
            installed = true;
            MODELS.lock().await
        }
    };
    if let Some(loaded) = cache.as_ref()
        && loaded.sha256 == language.pack.sha256
    {
        check_decoder(&loaded.models, language)?;
        return Ok((loaded.models.clone(), installed));
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(network_error)?;
    let asr = language.pack.get(&client, progress, &mut installed).await?;
    let vad = VAD.get(&client, progress, &mut installed).await?;
    let models = blocking(move || {
        Models::load(Files {
            asr: &inflate(asr)?,
            vad: &inflate(vad)?,
        })
        .map_err(|reason| {
            log::warn!("TinyASR model load: {reason}");
            Error::Model
        })
    })
    .await?;
    check_decoder(&models, language)?;
    let models = Arc::new(models);
    *cache = Some(Loaded {
        sha256: language.pack.sha256,
        models: models.clone(),
    });
    Ok((models, installed))
}

// Session::new silently falls back to another decoder for unknown codes.
fn check_decoder(models: &Models, language: Language) -> Result<(), Error> {
    if !models.langs().contains(&language.code) {
        log::warn!("TinyASR decoder missing from pinned pack");
        return Err(Error::Model);
    }
    Ok(())
}

/// Settings can prepare weights but never start recording.
pub async fn install(
    language: Language,
    cancel: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), Error> {
    let (progress, _updates) = watch::channel(Progress::Preparing);
    tokio::select! {
        _ = cancel => Err(Error::Cancelled),
        result = prepare(language,&progress) => result.map(|_| ()),
    }
}

pub async fn dictate(
    language: Language,
    stop: Receiver<()>,
    preview: watch::Sender<Progress>,
) -> Result<Outcome, Error> {
    let (models, installed) = {
        let ready = prepare(language, &preview);
        tokio::pin!(ready);
        // The same synchronous stop channel wakes the blocking CPAL loop.
        // Drop the pending HTTP future even if a server is stalled mid-read.
        loop {
            if !matches!(stop.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                return Err(Error::Cancelled);
            }
            tokio::select! {
                result = &mut ready => break result?,
                _ = preview.closed() => return Err(Error::Cancelled),
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    };
    if installed {
        // A slow download must never open the mic later without a fresh click.
        return Ok(Outcome::Installed);
    }
    blocking(move || capture(&models, language.code, stop, preview)).await
}

#[derive(Default)]
struct Transcript {
    committed: String,
    partial: Vec<Word>,
}

fn append(text: &mut String, words: &[Word]) {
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
                    append(&mut self.committed, &words);
                }
                Event::Replace(words) => {
                    *self = Self::default();
                    append(&mut self.committed, &words);
                }
                Event::Partial { open, tail } => {
                    self.partial = open;
                    self.partial.extend(tail);
                }
                Event::Language(_) | Event::Eou { .. } => {}
            }
        }
    }

    fn preview(&self) -> String {
        // Keep earlier words available when the user expands mid-recording.
        let mut text = self.committed.clone();
        append(&mut text, &self.partial);
        text
    }
}

// Position of the next output sample in units of 1/SAMPLE_RATE input
// frames, relative to the last frame. Integer arithmetic avoids clock drift.
struct Resampler {
    rate: u32,
    phase: u64,
    previous: Option<f32>,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        Self {
            rate: rate.max(1),
            phase: 0,
            previous: None,
        }
    }

    fn push(&mut self, mono: &[f32], done: bool) -> Vec<f32> {
        let mut pcm = Vec::new();
        let step = u64::from(SAMPLE_RATE);
        for &next in mono {
            if let Some(prev) = self.previous.replace(next) {
                while self.phase < step {
                    pcm.push(prev + (next - prev) * (self.phase as f32 / step as f32));
                    self.phase += u64::from(self.rate);
                }
                self.phase -= step;
            }
        }
        if done && let Some(last) = self.previous.take() {
            while self.phase < step {
                pcm.push(last);
                self.phase += u64::from(self.rate);
            }
        }
        pcm
    }
}

fn capture(
    models: &Models,
    code: &str,
    stop: Receiver<()>,
    preview: watch::Sender<Progress>,
) -> Result<Outcome, Error> {
    let mut decoder = Session::new(models, &[code], Default::default());
    let mut transcript = Transcript::default();
    if !matches!(stop.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
        return Err(Error::Cancelled);
    }
    let recording = start_recording().map_err(Error::Microphone)?;
    let mut stream = Some(recording._stream);
    preview
        .send(Progress::Listening(String::new()))
        .map_err(|_| Error::Cancelled)?;
    let mut resampler = Resampler::new(recording.sample_rate);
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
        let pcm = resampler.push(&mono, done);
        for chunk in pcm.chunks(1600) {
            let events = decoder.push(chunk);
            if !events.is_empty() {
                transcript.apply(events);
                preview.send_if_modified(|previous| {
                    let next = transcript.preview();
                    if matches!(previous, Progress::Listening(text) if *text == next) {
                        return false;
                    }
                    *previous = Progress::Listening(next);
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

    #[test]
    fn streaming_resampler_keeps_phase_across_callbacks() {
        for rate in [44100, 48000, 16000, 8000] {
            let samples: Vec<_> = (0..rate).map(|i| (i as f32 * 0.1).sin()).collect();
            let mut r = Resampler::new(rate);
            let mut actual: Vec<_> = samples.chunks(512).flat_map(|c| r.push(c, false)).collect();
            actual.extend(r.push(&[], true));
            let expected = super::super::resample(&samples, rate, SAMPLE_RATE);
            assert_eq!(actual.len(), SAMPLE_RATE as usize);
            assert_eq!(actual.len(), expected.len());
            assert!(
                actual
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| (a - b).abs() < 1e-5)
            );
        }
    }

    #[test]
    fn joined_partial_continues_committed_word() {
        let mut t = Transcript::default();
        let mut suffix = words("'s");
        suffix[0].join = true;
        t.apply(vec![
            Event::Commit(words("It")),
            Event::Partial {
                open: vec![],
                tail: suffix,
            },
        ]);
        assert_eq!(t.preview(), "It's");
    }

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
    fn expanded_preview_retains_earlier_words() {
        let mut t = Transcript::default();
        let long = "é".repeat(2000);
        t.apply(vec![Event::Commit(words(&long))]);
        assert_eq!(t.preview(), long);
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

#[cfg(test)]
#[test]
#[ignore = "requires the pinned compressed models in MAPLE_TINYASR_PACKS"]
fn validate_dictation_packs() {
    let root = std::path::PathBuf::from(std::env::var_os("MAPLE_TINYASR_PACKS").unwrap());
    let load = |asset: &Asset| {
        let bytes = std::fs::read(root.join(asset.name)).unwrap();
        assert!(asset.valid(&bytes), "{}", asset.name);
        inflate(bytes).ok().unwrap()
    };
    let vad = load(&VAD);
    let mut seen = std::collections::HashSet::new();
    for pack in catalog::LANGUAGES.iter().map(|l| l.pack) {
        if !seen.insert(pack.name) {
            continue;
        }
        let models = Models::load(Files {
            asr: &load(pack),
            vad: &vad,
        })
        .unwrap();
        for language in catalog::LANGUAGES
            .iter()
            .filter(|l| l.pack.name == pack.name)
        {
            assert!(
                check_decoder(&models, *language).is_ok(),
                "{}",
                language.code
            );
            let mut session = Session::new(&models, &[language.code], Default::default());
            assert_eq!(session.lang(), language.code);
            session.push(&[0.; 1600]);
            session.finish();
        }
    }
}
