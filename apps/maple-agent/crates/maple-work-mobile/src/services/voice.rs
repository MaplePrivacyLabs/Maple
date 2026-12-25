//! Use the phone's own signed-in Maple transport. Microphone data never
//! enters the remote control protocol or a task attachment.
use super::{AccountServices, OpenSecretClient};
use futures_util::TryStreamExt;
use maple_sdk::InferenceRequest;
use maple_work_voice as audio;
use std::sync::Arc;
use zeroize::Zeroizing;

#[derive(Clone, uniffi::Record)]
pub struct VoiceOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, uniffi::Record)]
pub struct SpeechOptions {
    pub voices: Vec<VoiceOption>,
    pub speeds: Vec<f32>,
    pub default_voice: String,
    pub default_speed: f32,
}

#[uniffi::export]
pub fn speech_options() -> SpeechOptions {
    SpeechOptions {
        voices: audio::TTS_VOICES
            .iter()
            .map(|&(id, label)| VoiceOption {
                id: id.into(),
                label: label.into(),
            })
            .collect(),
        speeds: audio::TTS_SPEEDS.to_vec(),
        default_voice: audio::DEFAULT_TTS_VOICE.into(),
        default_speed: audio::DEFAULT_TTS_SPEED,
    }
}

#[uniffi::export]
pub fn spoken_chunks(markdown: String) -> Vec<String> {
    audio::speech_chunks(&markdown)
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct VoiceAvailability {
    pub speech: bool,
    pub transcription: bool,
}

#[derive(uniffi::Enum)]
pub enum VoiceReply {
    Clip { bytes: Vec<u8> },
    Transcript { text: String },
    Plan,
    RateLimited,
    Unavailable,
    Cancelled,
    Empty,
    Invalid,
}

enum Voice {
    Speak {
        input: String,
        voice: String,
        speed: f32,
    },
    Transcribe(Zeroizing<Vec<u8>>),
}

impl Voice {
    fn request(&self) -> Option<audio::AudioRequest> {
        match self {
            Self::Speak {
                input,
                voice,
                speed,
            } if !input.trim().is_empty()
                && input.chars().count() <= 100_000
                && audio::TTS_VOICES.iter().any(|(id, _)| id == voice)
                && audio::TTS_SPEEDS.contains(speed) =>
            {
                audio::speech(input, voice, *speed).ok()
            }
            // 16 kHz, mono, signed PCM. Match the ten-minute desktop limit
            // with room for the extra header chunks written by AVFoundation.
            Self::Transcribe(wav)
                if wav.len() <= 19_200_000 + 65536
                    && wav.starts_with(b"RIFF")
                    && wav.get(8..12) == Some(b"WAVE") =>
            {
                audio::transcription(wav).ok()
            }
            _ => None,
        }
    }
}

async fn perform(client: Arc<OpenSecretClient>, voice: Voice) -> VoiceReply {
    let Some(request) = voice.request() else {
        return VoiceReply::Invalid;
    };
    let speech = matches!(voice, Voice::Speak { .. });
    drop(voice);
    let mut call = InferenceRequest::new(request.body.into());
    *call.method_mut() = http::Method::POST;
    *call.uri_mut() = http::Uri::from_static(request.path);
    call.headers_mut().insert(
        http::header::ACCEPT,
        http::HeaderValue::from_static(request.accept),
    );
    call.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    let response = match client.send_inference_request(call).await {
        Ok(response) => response,
        Err(error) => {
            return match error.api_status() {
                Some(402 | 403) => VoiceReply::Plan,
                Some(429) => VoiceReply::RateLimited,
                _ => VoiceReply::Unavailable,
            };
        }
    };
    match response.status().as_u16() {
        200..=299 => (),
        402 | 403 => return VoiceReply::Plan,
        429 => return VoiceReply::RateLimited,
        _ => return VoiceReply::Unavailable,
    }
    let limit = if speech {
        32 * 1024 * 1024
    } else {
        1024 * 1024
    };
    let mut body = Vec::new();
    let mut stream = response.into_body();
    loop {
        match stream.try_next().await {
            Ok(Some(bytes)) if body.len() + bytes.len() <= limit => body.extend_from_slice(&bytes),
            Ok(None) => break,
            _ => return VoiceReply::Invalid,
        }
    }
    // Do not copy provider error text, HTTP details or audio to diagnostics.
    if speech {
        match audio::speech_audio_from_body(body) {
            Ok(bytes) if !bytes.is_empty() => VoiceReply::Clip { bytes },
            _ => VoiceReply::Invalid,
        }
    } else {
        match audio::transcript(&body) {
            Ok(text) if !text.is_empty() => VoiceReply::Transcript { text },
            Ok(_) => VoiceReply::Empty,
            Err(_) => VoiceReply::Invalid,
        }
    }
}

impl AccountServices {
    async fn audio(&self, input: Voice) -> VoiceReply {
        let mut cancel = self.voice.subscribe();
        self.run(135, move |client| async move {
            tokio::select! {
                biased;
                _ = cancel.changed() => VoiceReply::Cancelled,
                reply = perform(client, input) => reply,
            }
        })
        .await
        .unwrap_or(VoiceReply::Unavailable)
    }
}

#[uniffi::export]
impl AccountServices {
    pub fn cancel_voice(&self) {
        self.voice.send_modify(|id| *id = id.wrapping_add(1));
    }

    pub async fn voice_availability(&self) -> Option<VoiceAvailability> {
        self.availability
            .get_or_try_init(|| async {
                self.run(20, |client| async move {
                    let audio = client
                        .get_model_catalog()
                        .await
                        .ok()?
                        .audio
                        .unwrap_or_default();
                    Some(VoiceAvailability {
                        speech: audio.speech.is_some_and(|endpoint| endpoint.available),
                        transcription: audio
                            .transcription
                            .is_some_and(|endpoint| endpoint.available),
                    })
                })
                .await
                .flatten()
                .ok_or(())
            })
            .await
            .ok()
            .copied()
    }

    pub async fn transcribe(&self, wav: Vec<u8>) -> VoiceReply {
        self.audio(Voice::Transcribe(Zeroizing::new(wav))).await
    }

    pub async fn speak(&self, input: String, voice: String, speed: f32) -> VoiceReply {
        self.audio(Voice::Speak {
            input,
            voice,
            speed,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_requests_share_desktop_options_and_refuse_invalid_inputs() {
        let current = speech_options();
        assert_eq!(current.voices.len(), 20);
        assert_eq!(current.speeds.len(), 6);
        let speak = |voice: &str, speed| Voice::Speak {
            input: "hello".into(),
            voice: voice.to_owned(),
            speed,
        };
        let request = speak(&current.default_voice, current.default_speed)
            .request()
            .unwrap();
        assert_eq!(request.path, "/v1/audio/speech");
        assert!(speak("unknown", current.default_speed).request().is_none());
        assert!(speak(&current.default_voice, f32::NAN).request().is_none());
        assert!(
            Voice::Transcribe(Zeroizing::new(b"not a recording".to_vec()))
                .request()
                .is_none()
        );
        assert!(spoken_chunks("~~~\ncode\n~~~".into()).is_empty());
    }
}
