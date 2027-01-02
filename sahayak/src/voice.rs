//! Speech into text, on this computer, with Telegram's TinyASR. The model of a language is 30-38 MB,
//! is loaded once from the internet, and is in memory only while it listens.

use crate::ui::Ui;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const MODELS: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models.json";
/// One minute is 2 MB.
const LONGEST: u64 = 3 * 3600 * 2 * tinyasr::SAMPLE_RATE as u64;
const SOUNDS: [&str; 11] = ["wav", "mp3", "ogg", "oga", "opus", "m4a", "flac", "aac", "amr", "wma", "weba"];

pub fn is_sound(path: &Path) -> bool {
    path.extension().is_some_and(|e| SOUNDS.iter().any(|s| e.eq_ignore_ascii_case(s)))
}

/// "hi" of "hi-Deva"
fn plain(lang: &str) -> String {
    lang.split(['-', '_']).next().unwrap_or_default().to_lowercase()
}

/// The newest file for a language that this version of the library can read, by the rule in TinyASR's
/// INTEGRATION.md: of two at the same version, the one that knows more variants of the language.
fn file_for(list: &Value, lang: &str, version: u64) -> Option<String> {
    let (lang, all) = (plain(lang), list.as_array()?);
    let fits = all.iter().filter_map(|e| {
        let variants = e["languages"].as_array()?.iter().filter(|l| l.as_str().is_some_and(|l| plain(l) == lang)).count();
        let v = e["version"].as_u64()?;
        (variants > 0 && v <= version).then_some(((v, variants), e["model"].as_str()?))
    });
    fits.max_by_key(|(k, _)| *k).map(|(_, url)| url.to_string())
}

async fn load(url: &str) -> Result<reqwest::Response, String> {
    let c = crate::web::client(url).connect_timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
    let r = c.get(url).send().await.and_then(reqwest::Response::error_for_status);
    r.map_err(|e| format!("can't get the speech model: {e}"))
}

/// The unpacked file behind an address, from the disk if it is there.
async fn unpacked(dir: &Path, url: &str) -> Result<PathBuf, String> {
    let name = url.rsplit('/').next().unwrap_or_default().trim_end_matches(".gz");
    let to = dir.join(name);
    if to.is_file() {
        return Ok(to);
    }
    let bytes = load(url).await?.bytes().await.map_err(|e| e.to_string())?;
    let packed = dir.join(format!("{name}-{}.gz", crate::sys::new_id()));
    std::fs::write(&packed, bytes).map_err(|e| format!("can't write into {}: {e}", dir.display()))?;
    let out = Command::new("gzip").arg("-df").arg(&packed).output().await.map_err(|e| format!("can't run gzip: {e}"));
    let ready = packed.with_extension("");
    match out {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let _ = std::fs::remove_file(&packed);
            return Err(format!("the speech model is damaged: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
        Err(e) => {
            let _ = std::fs::remove_file(&packed);
            return Err(e);
        }
    }
    std::fs::rename(&ready, &to).map_err(|e| e.to_string())?;
    Ok(to)
}

/// The model of a language and the one that tells speech from noise.
async fn models(ui: &Ui, home: &Path, lang: &str) -> Result<(PathBuf, PathBuf), String> {
    let dir = home.join("voice");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let list = dir.join("models.json");
    let version = u64::from(tinyasr::version());
    let known = std::fs::read(&list).ok().and_then(|t| serde_json::from_slice::<Value>(&t).ok());
    let all = match known {
        Some(v) => v,
        None => {
            ui.quiet("loading the speech model, which happens once…");
            let text = load(MODELS).await?.text().await.map_err(|e| e.to_string())?;
            let v = serde_json::from_str(&text).map_err(|e| format!("the list of speech models is damaged: {e}"))?;
            std::fs::write(&list, text).map_err(|e| e.to_string())?;
            v
        }
    };
    let model = file_for(&all, lang, version).ok_or_else(|| format!("there is no speech model for \"{lang}\""))?;
    let noise = file_for(&all, "silero", version).ok_or("the list of speech models has no voice detector")?;
    Ok((unpacked(&dir, &model).await?, unpacked(&dir, &noise).await?))
}

/// 16,000 samples a second as text.
async fn text(ui: &Ui, home: &Path, sound: Vec<u8>, lang: &str) -> Result<String, String> {
    let (model, noise) = models(ui, home, lang).await?;
    let lang = lang.to_string();
    let work = move || {
        let mut m = tinyasr::Models::load_file(model, noise).map_err(|e| format!("the speech model: {e}"))?;
        m.set_threads(std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2)).min(4));
        let mut t = tinyasr::Transcription::new(&m, &lang, tinyasr::DEFAULT_BEAM)?;
        let mut out = String::new();
        // Piece by piece, or an hour would be held in memory twice.
        let mut parts = sound.chunks(60 * 2 * tinyasr::SAMPLE_RATE as usize).peekable();
        while let Some(part) = parts.next() {
            t.push(&part.as_chunks().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0).collect::<Vec<_>>());
            if parts.peek().is_none() {
                t.finish();
            }
            for words in t.by_ref() {
                for w in words {
                    if !out.is_empty() && !w.join {
                        out.push(' ');
                    }
                    out += &w.text;
                }
            }
        }
        Ok::<_, String>(out)
    };
    tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string())?
}

/// What is said in a recording.
pub async fn hear(ui: &Ui, home: &Path, path: &Path, lang: &str) -> Result<String, String> {
    let rate = tinyasr::SAMPLE_RATE.to_string();
    let mut c = Command::new("ffmpeg");
    // A file could be a playlist that leads to other files or to the network.
    c.args(["-nostdin", "-v", "error", "-protocol_whitelist", "file", "-i"]).arg(path);
    c.args(["-vn", "-ac", "1", "-ar", &rate, "-f", "s16le", "-"]);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = c.spawn().map_err(|e| format!("recordings need ffmpeg, which can't be started: {e}"))?;
    let (Some(out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err("can't talk to ffmpeg".into());
    };
    let (mut sound, mut why) = (Vec::new(), String::new());
    let mut out = out.take(LONGEST + 1);
    let (read, _) = tokio::join!(out.read_to_end(&mut sound), err.read_to_string(&mut why));
    read.map_err(|e| e.to_string())?;
    if sound.len() as u64 > LONGEST {
        return Err("a recording can have three hours at most".into());
    }
    if sound.is_empty() {
        return Err(format!("there is no sound in it. {}", crate::text::one_line(&why, 200)));
    }
    text(ui, home, sound, lang).await
}

/// Writes down what somebody says into the microphone.
pub async fn listen(ui: &Ui, home: &Path, lang: &str) -> Result<String, String> {
    let rate = tinyasr::SAMPLE_RATE.to_string();
    // The first two come with PipeWire, PulseAudio and ALSA, which a Linux desktop has anyway.
    let recorders: [(&str, Vec<&str>); 3] = [
        ("parec", vec!["--format=s16le", "--channels=1", "--rate", &rate]),
        ("arecord", vec!["-q", "-t", "raw", "-f", "S16_LE", "-c", "1", "-r", &rate]),
        ("ffmpeg", vec!["-nostdin", "-v", "error", "-f", "pulse", "-i", "default", "-ac", "1", "-ar", &rate, "-f", "s16le", "-"]),
    ];
    let (program, args) = recorders
        .into_iter()
        .find(|(p, _)| crate::sys::which(p).is_some())
        .ok_or("there is no program to record with. On Arch Linux: sudo pacman -S libpulse")?;
    // The model is loaded before anybody speaks, so that nothing said is waited for.
    models(ui, home, lang).await?;
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(unix)]
    c.process_group(0); // Ctrl-C is for us
    let mut child = c.spawn().map_err(|e| format!("can't start {program}: {e}"))?;
    let out = child.stdout.take().ok_or("can't hear the recorder")?;
    let mut sound = Vec::new();
    let (mut out, mut ended) = (out.take(LONGEST), false);
    let done = tokio::select! {
        d = ui.done_talking() => d,
        _ = out.read_to_end(&mut sound) => { ended = true; true }
    };
    if !done {
        return Err("not listening any more".into());
    }
    if ended && sound.is_empty() {
        return Err(format!("{program} can't record. Is a microphone connected?"));
    }
    drop(child);
    text(ui, home, sound, lang).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn takes_the_newest_model_that_it_can_read() {
        let e = |langs: &[&str], name: &str, v: u64| json!({"languages": langs, "model": name, "version": v});
        let list = json!([
            e(&["silero-vad"], "vad", 10),
            e(&["en", "ru"], "old", 10),
            e(&["en-US", "en-GB"], "new", 11),
            e(&["en-US"], "later", 12),
            e(&["uz"], "one", 10),
            e(&["uz-Latn", "uz-Cyrl"], "more", 10),
        ]);
        let of = |l: &str, v: u64| file_for(&list, l, v);
        assert_eq!((of("en", 11), of("EN-gb", 10)), (Some("new".into()), Some("old".into())));
        assert_eq!((of("uz", 11), of("silero", 11), of("xx", 11)), (Some("more".into()), Some("vad".into()), None));
        assert!(is_sound(Path::new("a/Memo.OGG")) && !is_sound(Path::new("a.txt")));
    }
}
