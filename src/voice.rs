//! Voice input: record from the microphone, turn the recording into text.
//!
//! Recording uses a program that is already on most Linux desktops
//! (`pw-record`, `arecord` or `parecord`), so the app itself never opens an
//! audio device. Turning speech into text is done by something the user runs
//! locally, chosen in the settings:
//!
//! * a **command** such as `whisper-cli -m model.bin -l uk -nt -f {file}`
//!   (the text it prints is the result), or
//! * a **server** with the OpenAI transcription API (`POST /audio/transcriptions`):
//!   whisper.cpp's server, faster-whisper-server, LocalAI, or OpenAI itself.
//!
//! The recording is kept in the per-user runtime folder (memory, not disk, on
//! most systems), only as long as the transcription takes, and then deleted.
//! Nothing is recorded unless the button is pressed, and the recorder is
//! stopped whatever happens to the app.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// A recording stops by itself after this long (a forgotten button).
pub const MAX_RECORDING: Duration = Duration::from_secs(300);
/// Transcription gives up after this long.
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(180);
/// Recordings shorter than this are not worth sending anywhere.
const MIN_WAV_BYTES: u64 = 4_000;

/// The voice settings (copied from the config).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceConfig {
    /// Command template; `{file}` is the recording. Empty = not used.
    pub command: String,
    /// Base address of an OpenAI-style server, e.g. `http://127.0.0.1:8080/v1`.
    pub url: String,
    pub model: String,
    /// `uk`, `en`, ...; empty = let the model decide.
    pub language: String,
    /// Name of the environment variable that holds the server's key, if it needs one.
    pub api_key_env: String,
}

/// How a recording becomes text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    /// Program and arguments; `{file}` still stands in the arguments.
    Command(Vec<String>),
    Server {
        endpoint: String,
        model: String,
        language: String,
        api_key_env: String,
    },
}

impl Backend {
    /// What the user chose, or why nothing is set up. A command wins over a server.
    pub fn from_config(cfg: &VoiceConfig) -> Result<Backend, String> {
        if !cfg.command.trim().is_empty() {
            let words = split_words(&cfg.command)?;
            if !words.iter().any(|w| w.contains("{file}")) {
                return Err("voice_command must contain {file}, where the recording goes".into());
            }
            return Ok(Backend::Command(words));
        }
        if !cfg.url.trim().is_empty() {
            let base = cfg.url.trim().trim_end_matches('/');
            if !(base.starts_with("http://") || base.starts_with("https://")) {
                return Err("voice_url must start with http:// or https://".into());
            }
            let endpoint = if base.ends_with("/audio/transcriptions") {
                base.to_string()
            } else {
                format!("{base}/audio/transcriptions")
            };
            return Ok(Backend::Server {
                endpoint,
                model: cfg.model.trim().to_string(),
                language: cfg.language.trim().to_string(),
                api_key_env: cfg.api_key_env.trim().to_string(),
            });
        }
        Err(
            "Voice input is not set up yet. In Settings, fill in either a speech-to-text \
             command (for example whisper-cli) or the address of a transcription server \
             (voice_command or voice_url in config.toml)."
                .into(),
        )
    }

    /// Where the audio goes, for the tooltip of the button (never the key).
    pub fn describe(&self) -> String {
        match self {
            Backend::Command(words) => format!("command {}", words.first().map_or("", |w| w)),
            Backend::Server { endpoint, .. } => format!("server {endpoint}"),
        }
    }
}

/// Splits a command line into words: spaces separate, quotes group, `~/` is the
/// home folder. There is no shell: nothing else is interpreted.
pub fn split_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, c) => current.push(c),
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed in the voice command".into());
    }
    if started || !current.is_empty() {
        words.push(current);
    }
    if words.is_empty() {
        return Err("the voice command is empty".into());
    }
    let home = std::env::var("HOME").unwrap_or_default();
    Ok(words
        .into_iter()
        .map(|w| match w.strip_prefix("~/") {
            Some(rest) if !home.is_empty() => format!("{home}/{rest}"),
            _ => w,
        })
        .collect())
}

// ----- recording -----------------------------------------------------------------

/// The recorder programs we know, best first, with the arguments for 16 kHz mono WAV.
fn recorders(file: &Path) -> Vec<(&'static str, Vec<OsString>)> {
    let file = file.as_os_str().to_os_string();
    let args = |a: &[&str]| -> Vec<OsString> {
        a.iter()
            .map(OsString::from)
            .chain(std::iter::once(file.clone()))
            .collect()
    };
    vec![
        (
            "pw-record",
            args(&["--rate", "16000", "--channels", "1", "--format", "s16"]),
        ),
        (
            "arecord",
            args(&["-q", "-t", "wav", "-f", "S16_LE", "-r", "16000", "-c", "1"]),
        ),
        (
            "parecord",
            args(&[
                "--rate=16000",
                "--channels=1",
                "--format=s16le",
                "--file-format=wav",
            ]),
        ),
    ]
}

fn find_in(path_var: &OsStr, program: &str) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

/// Where recordings are written: the per-user runtime folder when there is one.
fn scratch_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

/// A running recording. Dropping it stops the recorder and deletes the file.
pub struct Recording {
    child: Option<Child>,
    file: PathBuf,
    started: Instant,
    program: &'static str,
}

impl Recording {
    /// Starts recording with the first recorder found on `path_var`.
    pub fn start_with(path_var: &OsStr) -> Result<Recording, String> {
        let file = scratch_dir().join(format!(
            "rustedchat-voice-{}-{}.wav",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        for (program, args) in recorders(&file) {
            let Some(exe) = find_in(path_var, program) else {
                continue;
            };
            let child = Command::new(exe)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("cannot start {program}: {e}"))?;
            return Ok(Recording {
                child: Some(child),
                file,
                started: Instant::now(),
                program,
            });
        }
        Err(
            "No recorder found. Install PipeWire's pw-record (package pipewire-bin), \
             or alsa-utils (arecord), or pulseaudio-utils (parecord)."
                .into(),
        )
    }

    pub fn start() -> Result<Recording, String> {
        Self::start_with(&std::env::var_os("PATH").unwrap_or_default())
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn program(&self) -> &'static str {
        self.program
    }

    /// Stops the recorder cleanly (SIGINT lets it finish the file's header) and
    /// returns the file, which the caller now owns and must delete.
    pub fn stop(mut self) -> Result<PathBuf, String> {
        if let Some(mut child) = self.child.take() {
            // `kill -INT`: the recorders write the WAV header when interrupted.
            let _ = Command::new("kill")
                .args(["-INT", &child.id().to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        let file = std::mem::take(&mut self.file);
        let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        if size < MIN_WAV_BYTES {
            let _ = std::fs::remove_file(&file);
            return Err(
                "The recording is empty or too short. Is the microphone muted or the wrong \
                 input selected in the system sound settings?"
                    .into(),
            );
        }
        Ok(file)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if !self.file.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

// ----- transcription -------------------------------------------------------------

/// Turns the recording into text and deletes the file, whatever the outcome.
pub async fn transcribe(backend: Backend, file: PathBuf) -> Result<String, String> {
    let result = match &backend {
        Backend::Command(words) => run_command(words, &file).await,
        Backend::Server {
            endpoint,
            model,
            language,
            api_key_env,
        } => run_server(endpoint, model, language, api_key_env, &file).await,
    };
    let _ = std::fs::remove_file(&file);
    let text = clean_transcript(&result?);
    if text.is_empty() {
        Err("Nothing was recognised. Speak closer to the microphone, or check the language.".into())
    } else {
        Ok(text)
    }
}

async fn run_command(words: &[String], file: &Path) -> Result<String, String> {
    let file_arg = file.display().to_string();
    let args: Vec<String> = words
        .iter()
        .map(|w| w.replace("{file}", &file_arg))
        .collect();
    let (program, rest) = args.split_first().ok_or("the voice command is empty")?;
    let output = tokio::time::timeout(
        TRANSCRIBE_TIMEOUT,
        tokio::process::Command::new(program)
            .args(rest)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "The speech-to-text command took too long and was stopped.".to_string())?
    .map_err(|e| format!("Cannot run {program}: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let tail: String = err
            .trim()
            .chars()
            .rev()
            .take(300)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(format!(
            "{program} failed ({}){}",
            output.status,
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[derive(Deserialize)]
struct TranscriptionReply {
    text: String,
}

async fn run_server(
    endpoint: &str,
    model: &str,
    language: &str,
    api_key_env: &str,
    file: &Path,
) -> Result<String, String> {
    let audio = std::fs::read(file).map_err(|e| format!("Cannot read the recording: {e}"))?;
    let boundary = format!(
        "----llmguirs{:x}",
        std::process::id() as u64 ^ audio.len() as u64
    );
    let mut fields = vec![("response_format", "json")];
    if !model.is_empty() {
        fields.push(("model", model));
    }
    if !language.is_empty() {
        fields.push(("language", language));
    }
    let body = multipart_body(&boundary, &fields, "audio.wav", "audio/wav", &audio);

    let client = reqwest::Client::builder()
        .user_agent(concat!("RustedChat/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(TRANSCRIBE_TIMEOUT)
        .build()
        .map_err(|e| format!("Cannot create the HTTP client: {e}"))?;
    let mut request = client
        .post(endpoint)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    if !api_key_env.is_empty() {
        let key = std::env::var(api_key_env).map_err(|_| {
            format!("The environment variable {api_key_env} (voice key) is not set.")
        })?;
        let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| format!("The value of {api_key_env} is not a valid key."))?;
        value.set_sensitive(true);
        request = request.header(reqwest::header::AUTHORIZATION, value);
    }
    let response = request.send().await.map_err(|e| {
        if e.is_connect() {
            format!("Cannot reach the transcription server at {endpoint}. Is it running?")
        } else if e.is_timeout() {
            "The transcription server took too long to answer.".to_string()
        } else {
            format!("Transcription request failed: {e}")
        }
    })?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let detail: String = text.chars().take(200).collect();
        return Err(format!(
            "The transcription server answered {status}: {detail}"
        ));
    }
    serde_json::from_str::<TranscriptionReply>(&text)
        .map(|r| r.text)
        .map_err(|_| "The transcription server's answer had no \"text\" field.".to_string())
}

/// A `multipart/form-data` body: the text fields, then the audio file.
pub fn multipart_body(
    boundary: &str,
    fields: &[(&str, &str)],
    file_name: &str,
    content_type: &str,
    file: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(file.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"{file_name}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Tidies what a speech-to-text tool printed: whisper.cpp prefixes lines with
/// timestamps and marks silence; some tools print progress to stdout too.
pub fn clean_transcript(raw: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for line in raw.lines() {
        let mut line = line.trim();
        // `[00:00:00.000 --> 00:00:03.000]   text`
        if line.starts_with('[')
            && let Some(end) = line.find(']')
            && line[..end].contains("-->")
        {
            line = line[end + 1..].trim();
        }
        let marker = line.to_uppercase();
        if line.is_empty()
            || matches!(
                marker.as_str(),
                "[BLANK_AUDIO]" | "[SILENCE]" | "(SILENCE)" | "[MUSIC]" | "[NOISE]"
            )
        {
            continue;
        }
        parts.push(line.to_string());
    }
    parts
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Appends dictated text to what is already in the message box.
pub fn append_to(input: &str, dictated: &str) -> String {
    if input.trim().is_empty() {
        dictated.to_string()
    } else if input.ends_with(char::is_whitespace) {
        format!("{input}{dictated}")
    } else {
        format!("{input} {dictated}")
    }
}

/// `m:ss` for the button.
pub fn format_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn cfg() -> VoiceConfig {
        VoiceConfig::default()
    }

    #[test]
    fn nothing_set_up_explains_what_to_do() {
        let err = Backend::from_config(&cfg()).expect_err("not configured");
        assert!(
            err.contains("voice_command") && err.contains("voice_url"),
            "{err}"
        );
    }

    #[test]
    fn a_command_is_split_without_a_shell_and_needs_the_file_placeholder() {
        let ok = Backend::from_config(&VoiceConfig {
            command: "whisper-cli -m '~/my models/base.bin' -l uk -nt -f {file}".into(),
            ..cfg()
        })
        .expect("valid");
        let Backend::Command(words) = ok else {
            panic!("a command")
        };
        let home = std::env::var("HOME").unwrap_or_default();
        assert_eq!(words[0], "whisper-cli");
        assert_eq!(
            words[2],
            format!("{home}/my models/base.bin"),
            "quotes keep a path with spaces, and a leading ~/ is the home folder"
        );
        assert_eq!(words.last().map(String::as_str), Some("{file}"));
        assert_eq!(
            split_words("run ~/x.bin").expect("ok")[1],
            format!("{home}/x.bin")
        );

        let err = Backend::from_config(&VoiceConfig {
            command: "whisper-cli -f x.wav".into(),
            ..cfg()
        })
        .expect_err("no placeholder");
        assert!(err.contains("{file}"));
        assert!(split_words("a 'unclosed").is_err());
        assert_eq!(split_words("a  b \"\" c").expect("ok"), ["a", "b", "", "c"]);
        // Shell syntax is not interpreted.
        assert_eq!(
            split_words("echo $HOME; rm x").expect("ok"),
            ["echo", "$HOME;", "rm", "x"]
        );
    }

    #[test]
    fn a_server_address_gets_the_transcription_path_and_a_command_wins() {
        let server = |url: &str| {
            Backend::from_config(&VoiceConfig {
                url: url.into(),
                model: "m".into(),
                ..cfg()
            })
        };
        for (given, endpoint) in [
            (
                "http://127.0.0.1:8080/v1",
                "http://127.0.0.1:8080/v1/audio/transcriptions",
            ),
            (
                "http://127.0.0.1:8080/v1/",
                "http://127.0.0.1:8080/v1/audio/transcriptions",
            ),
            (
                "https://api.openai.com/v1/audio/transcriptions",
                "https://api.openai.com/v1/audio/transcriptions",
            ),
        ] {
            match server(given).expect("valid") {
                Backend::Server { endpoint: e, .. } => assert_eq!(e, endpoint),
                other => panic!("{other:?}"),
            }
        }
        assert!(server("ftp://x").is_err());
        let both = Backend::from_config(&VoiceConfig {
            command: "stt {file}".into(),
            url: "http://127.0.0.1:1/v1".into(),
            ..cfg()
        })
        .expect("valid");
        assert!(
            matches!(both, Backend::Command(_)),
            "a local command is preferred"
        );
        assert!(both.describe().contains("stt"));
    }

    #[test]
    fn whisper_output_is_tidied() {
        assert_eq!(
            clean_transcript(
                "[00:00:00.000 --> 00:00:02.000]   Привіт, світе.\n[00:00:02.000 --> 00:00:03.500]  Як справи?\n"
            ),
            "Привіт, світе. Як справи?"
        );
        assert_eq!(clean_transcript(" [BLANK_AUDIO] \n"), "");
        assert_eq!(
            clean_transcript("  hello   there \n\n world "),
            "hello there world"
        );
        assert_eq!(
            clean_transcript("[not a timestamp] stays"),
            "[not a timestamp] stays"
        );
    }

    #[test]
    fn dictated_text_is_added_to_the_message_box_sensibly() {
        assert_eq!(append_to("", "hello"), "hello");
        assert_eq!(append_to("  \n", "hello"), "hello");
        assert_eq!(append_to("Fix this:", "the parser"), "Fix this: the parser");
        assert_eq!(
            append_to("Fix this: ", "the parser"),
            "Fix this: the parser"
        );
        assert_eq!(format_elapsed(Duration::from_secs(7)), "0:07");
        assert_eq!(format_elapsed(Duration::from_secs(125)), "2:05");
    }

    #[test]
    fn the_multipart_body_has_the_fields_and_the_audio_bytes_intact() {
        let audio = [0u8, 1, 2, 255, b'\r', b'\n', 7];
        let body = multipart_body(
            "BOUND",
            &[("model", "whisper-1"), ("language", "uk")],
            "a.wav",
            "audio/wav",
            &audio,
        );
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(
            "--BOUND\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n"
        ));
        assert!(text.contains("name=\"language\"\r\n\r\nuk\r\n"));
        assert!(
            text.contains("name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n")
        );
        assert!(text.ends_with("\r\n--BOUND--\r\n"));
        let at = body
            .windows(audio.len())
            .position(|w| w == audio)
            .expect("audio inside");
        assert!(at > 100, "the bytes follow the headers");
    }

    // ---- the command backend, with a script standing in for whisper ----

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    fn wav_file(dir: &Path) -> PathBuf {
        let path = dir.join("rec.wav");
        std::fs::write(&path, vec![1u8; 9000]).expect("write");
        path
    }

    #[tokio::test]
    async fn a_command_turns_the_recording_into_text_and_the_file_is_deleted() {
        let dir = tempfile::tempdir().expect("dir");
        // The "recognizer" reports the size of the file it was given.
        let stt = script(
            dir.path(),
            "stt",
            "printf '[00:00:00.000 --> 00:00:01.000]  heard %s bytes\\n' \"$(wc -c < \"$1\")\"",
        );
        let file = wav_file(dir.path());
        let backend = Backend::from_config(&VoiceConfig {
            command: format!("{} {{file}}", stt.display()),
            ..cfg()
        })
        .expect("valid");
        let text = transcribe(backend, file.clone()).await.expect("text");
        assert_eq!(text, "heard 9000 bytes");
        assert!(!file.exists(), "the recording is deleted after use");
    }

    #[tokio::test]
    async fn a_failing_or_silent_command_gives_a_clear_error_and_still_deletes_the_file() {
        let dir = tempfile::tempdir().expect("dir");
        let bad = script(dir.path(), "bad", "echo 'model file not found' >&2; exit 3");
        let file = wav_file(dir.path());
        let err = transcribe(
            Backend::Command(vec![bad.display().to_string(), "{file}".into()]),
            file.clone(),
        )
        .await
        .expect_err("fails");
        assert!(
            err.contains("model file not found") && err.contains("failed"),
            "{err}"
        );
        assert!(!file.exists());

        let silent = script(dir.path(), "silent", "echo '[BLANK_AUDIO]'");
        let file = wav_file(dir.path());
        let err = transcribe(
            Backend::Command(vec![silent.display().to_string(), "{file}".into()]),
            file,
        )
        .await
        .expect_err("nothing recognised");
        assert!(err.contains("Nothing was recognised"), "{err}");

        let file = wav_file(dir.path());
        let err = transcribe(
            Backend::Command(vec!["/no/such/program".into(), "{file}".into()]),
            file,
        )
        .await
        .expect_err("cannot start");
        assert!(err.contains("Cannot run"), "{err}");
    }

    // ---- the server backend, against a tiny local HTTP server ----

    /// Answers one request with `status` and `body`; returns the address and the raw request.
    fn serve_once(status: &str, body: &str) -> (String, Arc<Mutex<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = Arc::clone(&seen);
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut data = Vec::new();
            let mut buf = [0u8; 8192];
            // Read until the headers and the whole body (Content-Length) have arrived.
            loop {
                let n = stream.read(&mut buf).expect("read");
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data).to_lowercase();
                if let Some(h) = text.find("\r\n\r\n") {
                    let len = text[..h]
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if data.len() >= h + 4 + len {
                        break;
                    }
                }
            }
            *seen2.lock().expect("lock") = data;
            stream.write_all(reply.as_bytes()).expect("write");
        });
        (format!("http://{addr}/v1"), seen)
    }

    #[tokio::test]
    async fn a_server_gets_the_audio_model_language_and_key_and_its_text_comes_back() {
        let dir = tempfile::tempdir().expect("dir");
        let (url, seen) = serve_once("200 OK", r#"{"text":" Привіт, це тест. "}"#);
        // SAFETY of the test: a variable name no other test uses.
        unsafe { std::env::set_var("RUSTEDCHAT_TEST_VOICE_KEY", "secret-123") };
        let file = wav_file(dir.path());
        let backend = Backend::from_config(&VoiceConfig {
            url,
            model: "whisper-1".into(),
            language: "uk".into(),
            api_key_env: "RUSTEDCHAT_TEST_VOICE_KEY".into(),
            ..cfg()
        })
        .expect("valid");
        let text = transcribe(backend, file.clone()).await.expect("text");
        assert_eq!(text, "Привіт, це тест.");
        assert!(!file.exists(), "deleted after use");
        let request = String::from_utf8_lossy(&seen.lock().expect("lock")).into_owned();
        assert!(
            request.starts_with("POST /v1/audio/transcriptions "),
            "{}",
            &request[..60.min(request.len())]
        );
        let lower = request.to_lowercase();
        assert!(lower.contains("authorization: bearer secret-123"));
        assert!(lower.contains("multipart/form-data; boundary="));
        assert!(request.contains("name=\"model\"\r\n\r\nwhisper-1"));
        assert!(request.contains("name=\"language\"\r\n\r\nuk"));
        assert!(request.contains("filename=\"audio.wav\""));
    }

    #[tokio::test]
    async fn server_problems_are_reported_in_plain_words() {
        let dir = tempfile::tempdir().expect("dir");
        let server = |url: String| Backend::Server {
            endpoint: format!("{url}/audio/transcriptions"),
            model: String::new(),
            language: String::new(),
            api_key_env: String::new(),
        };
        let (url, _) = serve_once("401 Unauthorized", r#"{"error":"bad key"}"#);
        let err = transcribe(server(url), wav_file(dir.path()))
            .await
            .expect_err("401");
        assert!(err.contains("401") && err.contains("bad key"), "{err}");

        let (url, _) = serve_once("200 OK", r#"{"nope":1}"#);
        let err = transcribe(server(url), wav_file(dir.path()))
            .await
            .expect_err("shape");
        assert!(err.contains("no \"text\""), "{err}");

        // Nobody listens there.
        let err = transcribe(server("http://127.0.0.1:1/v1".into()), wav_file(dir.path()))
            .await
            .expect_err("refused");
        assert!(err.contains("Cannot reach"), "{err}");

        // A key variable that is not set is named, and the key is never in the message.
        let file = wav_file(dir.path());
        let err = transcribe(
            Backend::Server {
                endpoint: "http://127.0.0.1:1/v1/audio/transcriptions".into(),
                model: String::new(),
                language: String::new(),
                api_key_env: "RUSTEDCHAT_NOT_SET_ANYWHERE".into(),
            },
            file,
        )
        .await
        .expect_err("no key");
        assert!(err.contains("RUSTEDCHAT_NOT_SET_ANYWHERE"), "{err}");
    }

    // ---- the recorder, with a fake program on a private PATH ----

    fn fake_recorder_dir(body: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        script(dir.path(), "pw-record", body);
        dir
    }

    /// Waits until the fake recorder has made `<recording>.ready`, so a signal
    /// is not sent before its trap is in place, however busy the machine is.
    fn wait_ready(rec: &Recording) {
        let ready = PathBuf::from(format!("{}.ready", rec.file.display()));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the fake recorder never got ready"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_file(ready);
    }

    #[test]
    fn recording_starts_the_recorder_and_stop_finishes_the_file_with_sigint() {
        // The fake writes a "WAV" when interrupted, like the real recorders do.
        let dir = fake_recorder_dir(
            "for last; do :; done\ntrap 'head -c 20000 /dev/zero > \"$last\"; exit 0' INT\ntouch \"$last.ready\"\nwhile true; do sleep 0.05; done",
        );
        let rec = Recording::start_with(dir.path().as_os_str()).expect("starts");
        assert_eq!(rec.program(), "pw-record");
        wait_ready(&rec);
        std::thread::sleep(Duration::from_millis(100));
        assert!(rec.elapsed() >= Duration::from_millis(100));
        let file = rec.stop().expect("stopped");
        assert_eq!(std::fs::metadata(&file).expect("exists").len(), 20_000);
        std::fs::remove_file(file).expect("cleanup");
    }

    #[test]
    fn a_silent_recording_is_an_error_and_leaves_no_file() {
        let dir = fake_recorder_dir(
            "for last; do :; done\ntrap 'exit 0' INT\ntouch \"$last.ready\"\nwhile true; do sleep 0.05; done",
        );
        let rec = Recording::start_with(dir.path().as_os_str()).expect("starts");
        wait_ready(&rec);
        let err = rec.stop().expect_err("empty");
        assert!(err.contains("empty or too short"), "{err}");
    }

    #[test]
    fn dropping_a_recording_stops_the_recorder_and_deletes_the_file() {
        let dir = fake_recorder_dir(
            "for last; do :; done\necho $$ > \"$last.pid\"\nhead -c 9000 /dev/zero > \"$last\"\nwhile true; do sleep 0.05; done",
        );
        let rec = Recording::start_with(dir.path().as_os_str()).expect("starts");
        let file = rec.file.clone();
        let pid_file = PathBuf::from(format!("{}.pid", file.display()));
        // Wait (however busy the machine is) until the fake recorder has written
        // its pid and the whole recording.
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0) < 9000 {
            assert!(Instant::now() < deadline, "the fake recorder never wrote");
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("pid")
            .trim()
            .parse()
            .expect("number");
        drop(rec);
        assert!(!file.exists(), "the half-made recording is deleted");
        std::thread::sleep(Duration::from_millis(200));
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "the recorder process is gone");
        let _ = std::fs::remove_file(pid_file);
    }

    #[test]
    fn without_any_recorder_the_error_says_what_to_install() {
        let empty = tempfile::tempdir().expect("dir");
        let err = Recording::start_with(empty.path().as_os_str())
            .err()
            .expect("fails");
        assert!(
            err.contains("pw-record") && err.contains("arecord"),
            "{err}"
        );
    }

    /// With the real recorder and microphone: a short recording becomes a WAV file.
    #[test]
    #[ignore = "records one second from the real microphone"]
    fn the_real_recorder_makes_a_wav_file() {
        let rec = Recording::start().expect("a recorder is installed");
        println!("recording with {}", rec.program());
        std::thread::sleep(Duration::from_millis(1200));
        let file = rec.stop().expect("a recording");
        let bytes = std::fs::read(&file).expect("read");
        std::fs::remove_file(&file).expect("cleanup");
        println!("{} bytes", bytes.len());
        assert_eq!(&bytes[..4], b"RIFF");
        // pw-record needs about half a second to start, so a 1.2 s run holds ~0.6 s.
        assert!(bytes.len() > 8_000, "some audio was recorded");
    }
}
