//! Native on-device dictation. Only public model downloads use the network.
//! The worker owns its CPAL stream and decoder. Dropping the stop sender
//! cancels capture without committing a transcript.
use super::{AtomicBool, MAX_RECORDING, Ordering, start_recording};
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
    RecognitionStalled,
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
        client: &mut Option<reqwest::Client>,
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
        if client.is_none() {
            *client = Some(
                reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(15))
                    .read_timeout(Duration::from_secs(60))
                    .timeout(Duration::from_secs(600))
                    .redirect(reqwest::redirect::Policy::none())
                    .referer(false)
                    .build()
                    .map_err(network_error)?,
            );
        }
        let mut response = client
            .as_ref()
            .ok_or(Error::Model)?
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(network_error)?;
        if !response.status().is_success() {
            return Err(Error::Model);
        }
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
            for attempt in 0..=4 {
                match tmp.persist(&path) {
                    Ok(_) => break,
                    Err(e) => {
                        if std::fs::metadata(&path).is_ok_and(|m| m.len() == self.bytes as u64)
                            && std::fs::read(&path).is_ok_and(|bytes| self.valid(&bytes))
                        {
                            break;
                        }
                        if attempt == 4
                            || !(e.error.kind() == std::io::ErrorKind::PermissionDenied
                                || e.error.raw_os_error() == Some(32))
                        {
                            return Err(failure("cache persist")(e.error));
                        }
                        tmp = e.file;
                        std::thread::sleep(Duration::from_millis(40 << attempt));
                    }
                }
            }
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
    last_used: std::time::Instant,
}
static MODELS: std::sync::Mutex<Option<Loaded>> = std::sync::Mutex::new(None);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LOAD: Mutex<()> = Mutex::const_new(());
static MICROPHONE: Mutex<()> = Mutex::const_new(());

pub fn clear_models() {
    let mut cache = MODELS.lock().unwrap();
    GENERATION.fetch_add(1, Ordering::AcqRel);
    *cache = None;
}

fn warm(language: Language) -> Option<Arc<Models>> {
    MODELS
        .lock()
        .unwrap()
        .as_mut()
        .filter(|l| l.sha256 == language.pack.sha256)
        .map(|l| {
            l.last_used = std::time::Instant::now();
            l.models.clone()
        })
}

// One timer per loaded pack. A live decoder holds a strong reference.
async fn evict_idle(pack: std::sync::Weak<Models>) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut cache = MODELS.lock().unwrap();
        if !cache
            .as_ref()
            .is_some_and(|l| pack.ptr_eq(&Arc::downgrade(&l.models)))
        {
            return;
        }
        let Some(loaded) = cache.as_mut() else { return };
        if pack.strong_count() > 1 {
            loaded.last_used = std::time::Instant::now();
        } else if loaded.last_used.elapsed() >= Duration::from_secs(300) {
            *cache = None;
            return;
        }
    }
}

async fn prepare(
    language: Language,
    progress: &watch::Sender<Progress>,
) -> Result<(Arc<Models>, bool), Error> {
    let generation = GENERATION.load(Ordering::Acquire);
    if let Some(models) = warm(language) {
        check_decoder(&models, language)?;
        return Ok((models, false));
    }
    let mut client = None;
    let mut installed = false;
    let asr = language
        .pack
        .get(&mut client, progress, &mut installed)
        .await?;
    let vad = VAD.get(&mut client, progress, &mut installed).await?;
    // Move the guard into blocking work so cancellation cannot overlap two inflations.
    let guard = LOAD.lock().await;
    if let Some(models) = warm(language) {
        check_decoder(&models, language)?;
        return Ok((models, installed));
    }
    {
        let mut cache = MODELS.lock().unwrap();
        if generation != GENERATION.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        *cache = None;
    }
    let (mut models, _guard) = blocking(move || {
        let models = Models::load(Files {
            asr: &inflate(asr)?,
            vad: &inflate(vad)?,
        })
        .map_err(|reason| {
            log::warn!("TinyASR model load: {reason}");
            Error::Model
        })?;
        Ok((models, guard))
    })
    .await?;
    models.set_threads(
        std::thread::available_parallelism()
            .map_or(2, usize::from)
            .clamp(1, 4),
    );
    check_decoder(&models, language)?;
    let models = Arc::new(models);
    let mut cache = MODELS.lock().unwrap();
    if generation != GENERATION.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    tokio::spawn(evict_idle(Arc::downgrade(&models)));
    *cache = Some(Loaded {
        sha256: language.pack.sha256,
        models: models.clone(),
        last_used: std::time::Instant::now(),
    });
    Ok((models, installed))
}

// Require an exact code before accepting a pack, even when a base language matches.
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

pub struct Stop {
    tx: std::sync::mpsc::Sender<()>,
    stopped: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}
impl Stop {
    pub fn new(tx: std::sync::mpsc::Sender<()>) -> Self {
        Self {
            tx,
            stopped: Arc::default(),
            cancelled: Arc::default(),
        }
    }
    pub fn finished(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    pub fn finish(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.tx.send(());
    }
    pub fn cutoff(&self) -> (Arc<AtomicBool>, Arc<AtomicBool>) {
        (self.stopped.clone(), self.cancelled.clone())
    }
}
impl Drop for Stop {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.stopped.store(true, Ordering::Release);
    }
}

pub async fn dictate(
    flags: (Arc<AtomicBool>, Arc<AtomicBool>),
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
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("maple-dictation".into())
        .spawn(move || {
            let _owner = MICROPHONE.blocking_lock();
            let result = capture(&models, language.code, stop, preview, flags);
            if let Some(cached) = MODELS.lock().unwrap().as_mut()
                && Arc::ptr_eq(&cached.models, &models)
            {
                cached.last_used = std::time::Instant::now();
            }
            let _ = tx.send(result);
        })
        .map_err(|e| Error::Microphone(e.to_string()))?;
    rx.await.map_err(|_| Error::Cancelled)?
}

#[derive(Default)]
struct Transcript {
    // A replacement from a fresh decoder covers its own segment only.
    frozen: usize,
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
                    self.committed.truncate(self.frozen);
                    self.partial.clear();
                    append(&mut self.committed, &words);
                }
                Event::Partial { open, tail } => {
                    self.partial = open;
                    self.partial.extend(tail);
                }
                Event::Eou { .. } => {}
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
    taps: Vec<f32>,
    history: Vec<f32>,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        // Windowed sinc, 7 kHz cutoff. Keep history across callback boundaries.
        let mut taps = vec![1.];
        if rate > SAMPLE_RATE {
            let fc = 7000. / rate as f64;
            let half = (rate / 1000).clamp(16, 192) as i32;
            taps = (-half..=half)
                .map(|i| {
                    let x = std::f64::consts::PI * i as f64;
                    if i == 0 {
                        2. * fc
                    } else {
                        (2. * fc * x).sin() / x * (0.54 + 0.46 * (x / half as f64).cos())
                    }
                })
                .map(|x| x as f32)
                .collect();
            let sum = taps.iter().sum::<f32>();
            for t in &mut taps {
                *t /= sum;
            }
        }
        Self {
            history: vec![0.; taps.len()],
            taps,
            rate: rate.max(1),
            phase: 0,
            previous: None,
        }
    }

    fn push(&mut self, mono: &[f32], done: bool) -> Vec<f32> {
        let mut pcm = Vec::new();
        let step = u64::from(SAMPLE_RATE);
        for &next in mono {
            self.history.rotate_right(1);
            self.history[0] = next;
            let next = self
                .history
                .iter()
                .zip(&self.taps)
                .map(|(x, t)| x * t)
                .sum::<f32>();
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
    flags: (Arc<AtomicBool>, Arc<AtomicBool>),
) -> Result<Outcome, Error> {
    let mut decoder = Session::new(models, code, Default::default()).map_err(|_| Error::Model)?;
    let mut transcript = Transcript::default();
    let mut uncommitted_samples = 0usize;
    if !matches!(stop.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
        return Err(Error::Cancelled);
    }
    let (stopped, cancelled) = flags;
    let recording = start_recording(stopped.clone()).map_err(Error::Microphone)?;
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
        let check = || {
            if recording.failed.load(Ordering::Acquire) {
                return Err(Error::Microphone(
                    "Microphone disconnected or audio buffer overrun".into(),
                ));
            }
            if preview.is_closed() || cancelled.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            Ok(())
        };
        check()?;
        let mono: Vec<_> = (0..recording.samples.len())
            .filter_map(|_| recording.samples.pop())
            .collect();
        let pcm = resampler.push(&mono, done);
        for chunk in pcm.chunks(1600) {
            check()?;
            // A stalled decoder can keep re-decoding an ever-growing open
            // region on noise (#127). Bound the region even on fast CPUs.
            // An unresolved partial must stay editable and never auto-send.
            if uncommitted_samples >= 30 * SAMPLE_RATE as usize {
                if !transcript.partial.is_empty() {
                    return Err(Error::RecognitionStalled);
                }
                decoder =
                    Session::new(models, code, Default::default()).map_err(|_| Error::Model)?;
                transcript.frozen = transcript.committed.len();
                uncommitted_samples = 0;
            }
            let events = decoder.push(chunk);
            uncommitted_samples += chunk.len();
            if events.iter().any(|event|matches!(event, Event::Commit(words)|Event::Replace(words) if !words.is_empty())){
                uncommitted_samples=0;
            }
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
            let expected = Resampler::new(rate).push(&samples, true);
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
    fn resampling_rejects_ultrasonic_alias_and_handles_odd_callbacks() {
        let samples: Vec<_> = (0..48001)
            .map(|i| {
                let t = i as f32 / 48000.;
                (std::f32::consts::TAU * (9500. + 5000. * t) * t).sin()
            })
            .collect();
        let mut r = Resampler::new(48000);
        let mut actual = Vec::new();
        let mut start = 0;
        while start < samples.len() {
            let end = (start + 1 + (start * 73 + 480) % 997).min(samples.len());
            actual.extend(r.push(&samples[start..end], end == samples.len()));
            start = end;
        }
        assert_eq!(actual.len(), 16001);
        assert_eq!(actual, Resampler::new(48000).push(&samples, true));
        assert!(actual[100..].iter().all(|v| v.abs() < 0.02));
    }

    #[test]
    fn replacement_after_decoder_restart_preserves_frozen_words() {
        let mut t = Transcript::default();
        t.apply(vec![Event::Commit(words("first"))]);
        t.frozen = t.committed.len();
        t.apply(vec![
            Event::Commit(words("old")),
            Event::Replace(words("new")),
        ]);
        assert_eq!(t.preview(), "first new");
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
            let mut session = Session::new(&models, language.code, Default::default()).unwrap();
            assert_eq!(session.lang(), language.code);
            session.push(&[0.; 1600]);
            session.finish();
        }
    }
}
