//! Portable voice contract for Maple Work. The caller owns the signed-in
//! Maple client. Only the native shell owns the microphone and audio route.
mod chunks;
pub use chunks::speech_chunks;

const TTS_MODEL: &str = "voxtral-tts";
const TRANSCRIPTION_MODEL: &str = "whisper-large-v3";

/// Voxtral voice ids with their labels, in the order the settings menu
/// lists them. Mirrors the Maple web app.
pub const TTS_VOICES: [(&str, &str); 20] = [
    ("neutral_female", "Neutral — Female"),
    ("neutral_male", "Neutral — Male"),
    ("casual_female", "Casual — Female"),
    ("casual_male", "Casual — Male"),
    ("cheerful_female", "Cheerful — Female"),
    ("ar_male", "Arabic-accented — Male"),
    ("de_female", "German-accented — Female"),
    ("de_male", "German-accented — Male"),
    ("es_female", "Spanish-accented — Female"),
    ("es_male", "Spanish-accented — Male"),
    ("fr_female", "French-accented — Female"),
    ("fr_male", "French-accented — Male"),
    ("hi_female", "Hindi-accented — Female"),
    ("hi_male", "Hindi-accented — Male"),
    ("it_female", "Italian-accented — Female"),
    ("it_male", "Italian-accented — Male"),
    ("nl_female", "Dutch-accented — Female"),
    ("nl_male", "Dutch-accented — Male"),
    ("pt_female", "Portuguese-accented — Female"),
    ("pt_male", "Portuguese-accented — Male"),
];

/// Speech speeds the settings menu offers.
pub const TTS_SPEEDS: [f32; 6] = [0.8, 1.0, 1.2, 1.5, 1.8, 2.0];
pub const DEFAULT_TTS_VOICE: &str = "casual_female";
pub const DEFAULT_TTS_SPEED: f32 = 1.0;

pub struct AudioRequest {
    pub path: &'static str,
    pub accept: &'static str,
    pub body: Vec<u8>,
}

pub fn speech(text: &str, voice: &str, speed: f32) -> Result<AudioRequest, String> {
    let body = serde_json::to_vec(&serde_json::json!({
        "input": text,
        "model": TTS_MODEL,
        "voice": voice,
        "speed": speed,
    }))
    .map_err(|error| error.to_string())?;
    Ok(AudioRequest {
        path: "/v1/audio/speech",
        accept: "audio/wav",
        body,
    })
}

pub fn transcription(wav: &[u8]) -> Result<AudioRequest, String> {
    use base64::Engine;

    let body = serde_json::to_vec(&serde_json::json!({
        "file": base64::engine::general_purpose::STANDARD.encode(wav),
        "filename": "recording.wav",
        "content_type": "audio/wav",
        "model": TRANSCRIPTION_MODEL,
    }))
    .map_err(|error| error.to_string())?;
    Ok(AudioRequest {
        path: "/v1/audio/transcriptions",
        accept: "application/json",
        body,
    })
}

pub fn transcript(body: &[u8]) -> Result<String, String> {
    let parsed: serde_json::Value = serde_json::from_slice(body)
        .map_err(|error| format!("Transcription returned invalid JSON: {error}"))?;
    Ok(parsed
        .get("text")
        .and_then(|text| text.as_str())
        .unwrap_or_default()
        .trim()
        .to_string())
}

/// The WAV bytes of a 2xx text-to-speech body. The SDK reports the
/// encrypted envelope's `application/json` content type even after it
/// decrypts the body, so the bytes decide: a WAV header is audio, JSON is
/// a provider error (or a JSON-wrapped base64 clip).
pub fn speech_audio_from_body(body: Vec<u8>) -> Result<Vec<u8>, String> {
    if body.is_empty() {
        return Err("Text-to-speech returned an empty audio file".to_string());
    }
    if body.starts_with(b"RIFF") {
        return Ok(body);
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        // Not WAV and not JSON: some other audio container. Let the
        // decoder decide.
        return Ok(body);
    };
    if let Some(detail) = audio_error_detail(&body) {
        return Err(format!(
            "Text-to-speech provider returned an error: {detail}"
        ));
    }
    if let Some(audio) = find_base64_audio(&value) {
        return Ok(audio);
    }
    Err("Text-to-speech provider returned an error response".to_string())
}

/// The first string anywhere in `value` that base64-decodes to audio.
/// Strings shorter than a WAV header cannot be a clip.
fn find_base64_audio(value: &serde_json::Value) -> Option<Vec<u8>> {
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

    match value {
        serde_json::Value::String(text) if text.len() >= 64 => {
            let text = text.trim();
            [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
                .iter()
                .find_map(|engine| engine.decode(text).ok())
                .filter(|decoded| looks_like_audio(decoded))
        }
        serde_json::Value::Array(items) => items.iter().find_map(find_base64_audio),
        serde_json::Value::Object(map) => map.values().find_map(find_base64_audio),
        _ => None,
    }
}

/// WAV, or another container a native client may decode; anything but obvious
/// text.
fn looks_like_audio(bytes: &[u8]) -> bool {
    bytes.len() >= 64
        && (bytes.starts_with(b"RIFF")
            || bytes.starts_with(b"fLaC")
            || bytes.starts_with(b"OggS")
            || bytes.starts_with(b"ID3")
            || bytes.starts_with(&[0xFF, 0xFB])
            || bytes.starts_with(&[0xFF, 0xF3])
            || (bytes.len() > 12 && &bytes[4..8] == b"ftyp"))
}

/// The `message`, `detail`, or `error` text of a JSON error body.
pub fn audio_error_detail(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    ["message", "detail", "error"]
        .iter()
        .find_map(|key| {
            let field = value.get(key)?;
            field
                .as_str()
                .map(str::to_string)
                .or_else(|| field.get("message")?.as_str().map(str::to_string))
        })
        .map(|detail| detail.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|detail| !detail.is_empty())
}

#[cfg(test)]
mod speech_body_tests {
    use super::speech_audio_from_body;

    #[test]
    fn speech_and_dictation_wire_shapes_are_stable() {
        let speech = super::speech("Lead in.", super::DEFAULT_TTS_VOICE, 1.5).unwrap();
        assert_eq!(speech.path, "/v1/audio/speech");
        assert_eq!(speech.accept, "audio/wav");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&speech.body).unwrap(),
            serde_json::json!({"voice":"casual_female","speed":1.5,"input":"Lead in.","model":"voxtral-tts"})
        );
        let request = super::transcription(b"123").unwrap();
        assert_eq!(request.path, "/v1/audio/transcriptions");
        assert_eq!(request.accept, "application/json");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
            serde_json::json!({"model":"whisper-large-v3","filename":"recording.wav","content_type":"audio/wav","file":"MTIz"})
        );
        assert_eq!(
            super::transcript(br#"{"text":"  A few words.\n "}"#).unwrap(),
            "A few words."
        );
        assert!(super::transcript(b"bad response").is_err());
    }

    #[test]
    fn wav_bytes_pass_through() {
        let wav = b"RIFF\x00\x00\x00\x00WAVE".to_vec();
        assert_eq!(speech_audio_from_body(wav.clone()).unwrap(), wav);
    }

    #[test]
    fn json_error_is_reported() {
        let body = br#"{"error":{"message":"voice not found"}}"#.to_vec();
        assert_eq!(
            speech_audio_from_body(body).unwrap_err(),
            "Text-to-speech provider returned an error: voice not found"
        );
    }

    #[test]
    fn json_wrapped_base64_is_decoded_wherever_it_sits() {
        use base64::Engine;
        let mut wav = b"RIFF\x00\x00\x00\x00WAVE".to_vec();
        wav.resize(128, 0);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&wav);
        for body in [
            format!(r#"{{"audio":"{encoded}"}}"#),
            format!(r#"{{"result":{{"clip":{{"b64":"{encoded}"}}}},"id":"x"}}"#),
            format!(r#"[{{"data":"{encoded}"}}]"#),
        ] {
            assert_eq!(speech_audio_from_body(body.into_bytes()).unwrap(), wav);
        }
    }

    #[test]
    fn json_without_audio_is_an_error() {
        let body = br#"{"status":"ok","note":"short"}"#.to_vec();
        assert!(speech_audio_from_body(body).is_err());
    }

    #[test]
    fn empty_body_is_an_error() {
        assert!(speech_audio_from_body(Vec::new()).is_err());
    }
}
