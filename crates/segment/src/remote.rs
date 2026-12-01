//! Private SAM 3 transport. Bind the worker to loopback and forward it over SSH.
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use crate::{BoxPrompt, Click, Encoded, INPUT, MASK_SIDE, MAX_BOXES, Sam3};
use serde::{Deserialize, Serialize};

const CONTROL_LIMIT: usize = 16 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(9 * 60);
/// The score a Describe phrase needs (the reference default).
pub const TEXT_THRESHOLD: f32 = 0.5;
/// The score a Subject, Sky or Background phrase needs (official PR #3109 lowered it for these).
pub const CONCEPT_THRESHOLD: f32 = 0.40;
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
pub const ENV: &str = "LIGHTCRAFT_SAM3_REMOTE";

#[derive(Serialize, Deserialize)]
pub enum Operation {
    Prepare,
    Clicks(Vec<[f32; 3]>),
    /// An Object selection with boxes (issue #490): its clicks `[x, y, include]` and boxes `[x0, y0, x1, y1, add]`
    /// ([`Sam3::segment_prompt`]).
    Boxes(Vec<[f32; 3]>, Vec<[f32; 5]>),
    Text(String),
    /// Like `Text`, with the looser score of Subject, Sky and Background ([`CONCEPT_THRESHOLD`]); `true`: only the
    /// main subject's instances (Subject and Background).
    Concept(String, bool),
    /// The photo's subject among its people and animals ([`Sam3::segment_subject`]), from where
    /// the camera focused (normalized `[x, y]`) when the file records it.
    Subject(Option<[f32; 2]>),
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub width: usize,
    pub height: usize,
    pub temporary: bool,
    pub operation: Operation,
}

impl Request {
    pub fn validate(&self) -> Result<(), String> {
        if self.width > INPUT || self.height > INPUT || (self.width == 0) != (self.height == 0) {
            return Err("invalid SAM image dimensions".into());
        }
        if self.temporary && self.width == 0 {
            return Err("detail pass requires an image".into());
        }
        match &self.operation {
            Operation::Prepare | Operation::Subject(None) => {}
            Operation::Subject(Some(f)) if f.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) => {}
            Operation::Text(text) | Operation::Concept(text, _) if text.len() <= 4096 && text.split([',', ';']).any(|p| !p.trim().is_empty()) => {}
            Operation::Clicks(clicks)
                if !clicks.is_empty()
                    && clicks.len() <= 64
                    && clicks.iter().all(|c| {
                        c.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&c[0]) && (0.0..=1.0).contains(&c[1]) && (c[2] == 0.0 || c[2] == 1.0)
                    })
                    && clicks.iter().any(|c| c[2] == 1.0) => {}
            Operation::Boxes(clicks, boxes)
                if clicks.len() <= 64
                    && clicks.iter().all(|c| {
                        c.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&c[0]) && (0.0..=1.0).contains(&c[1]) && (c[2] == 0.0 || c[2] == 1.0)
                    })
                    && !boxes.is_empty()
                    && boxes.len() <= MAX_BOXES
                    && boxes.iter().all(|b| b[..4].iter().all(|v| (0.0..=1.0).contains(v)) && to_box(b).valid() && (b[4] == 0.0 || b[4] == 1.0))
                    && (clicks.iter().any(|c| c[2] == 1.0) || boxes.iter().any(|b| b[4] == 1.0)) => {}
            _ => return Err("invalid SAM prompt".into()),
        }
        Ok(())
    }
}

pub fn configured() -> Option<String> {
    std::env::var(ENV).ok().filter(|v| !v.trim().is_empty())
}

pub fn read_frame(reader: &mut impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut size = [0; 4];
    reader.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "SAM frame exceeds limit"));
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data)?;
    Ok(data)
}

fn write_frame(writer: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let size = u32::try_from(data.len()).map_err(io::Error::other)?;
    writer.write_all(&size.to_be_bytes())?;
    writer.write_all(data)
}

pub struct Client {
    stream: TcpStream,
    pub key: Option<u64>,
}

impl Client {
    pub fn connect(endpoint: &str) -> Result<Self, String> {
        let address: SocketAddr = endpoint.parse().map_err(|e| format!("SAM endpoint must be an IP:port: {e}"))?;
        if !address.ip().is_loopback() {
            return Err("SAM endpoint must be loopback; use an SSH tunnel for remote access".into());
        }
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
        Ok(Self { stream, key: None })
    }

    pub fn request(&mut self, request: &Request, rgb: &[u8]) -> Result<Option<Vec<f32>>, String> {
        request.validate()?;
        if rgb.len() != request.width * request.height * 3 {
            return Err("SAM RGB buffer size does not match dimensions".into());
        }
        let bytes = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        write_frame(&mut self.stream, &bytes).map_err(|e| e.to_string())?;
        write_frame(&mut self.stream, rgb).map_err(|e| e.to_string())?;
        let response = read_frame(&mut self.stream, RESPONSE_LIMIT).map_err(|e| e.to_string())?;
        let result: Result<Option<Vec<f32>>, String> = serde_json::from_slice(&response).map_err(|e| e.to_string())?;
        let logits = result?;
        if logits.as_ref().is_some_and(|v| v.len() != MASK_SIDE * MASK_SIDE || v.iter().any(|n| !n.is_finite())) {
            return Err("invalid SAM mask response".into());
        }
        Ok(logits)
    }
}

/// Extract text-prompted segmentation logits for a compound prompt with alternative groups (`|`)
/// and comma-separated phrase lists; a phrase needs a score of `threshold`, and with `main_only` only the main
/// subject's instances count.
pub fn text_logits(model: &mut Sam3, enc: &mut Encoded, text: &str, threshold: f32, main_only: bool) -> crate::Result<Option<Vec<f32>>> {
    phrase_logits(model, enc, text, threshold, main_only, false)
}

/// [`text_logits`] for Subject, Sky and Background's fixed phrases, at [`CONCEPT_THRESHOLD`]: their text features are
/// stored beside the model, so the text encoder is not loaded for them ([`Sam3::segment_concept`], issue #437).
pub fn concept_logits(model: &mut Sam3, enc: &mut Encoded, text: &str, main_only: bool) -> crate::Result<Option<Vec<f32>>> {
    phrase_logits(model, enc, text, CONCEPT_THRESHOLD, main_only, true)
}

fn phrase_logits(model: &mut Sam3, enc: &mut Encoded, text: &str, threshold: f32, main_only: bool, fixed: bool) -> crate::Result<Option<Vec<f32>>> {
    // (a fixed text lists several phrases: an encoder loaded for the first stays for the rest, then goes)
    if !fixed {
        return groups_logits(model, enc, text, threshold, main_only, false);
    }
    model.hold_text_encoder(true);
    let out = groups_logits(model, enc, text, threshold, main_only, true);
    model.hold_text_encoder(false);
    out
}

fn groups_logits(model: &mut Sam3, enc: &mut Encoded, text: &str, threshold: f32, main_only: bool, fixed: bool) -> crate::Result<Option<Vec<f32>>> {
    let mut best_group: Option<(f32, Vec<f32>)> = None;
    for group in text.split('|').map(str::trim).filter(|g| !g.is_empty()) {
        let mut merged: Option<Vec<f32>> = None;
        let mut group_score = 0.0f32;
        for phrase in group.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
            let p = if fixed {
                model.segment_concept(enc, phrase, threshold, main_only)?
            } else {
                model.segment_text_with(enc, phrase, threshold, main_only)?
            };
            if let Some(p) = p {
                group_score = group_score.max(p.score);
                if let Some(m) = &mut merged {
                    for (a, b) in m.iter_mut().zip(p.logits) {
                        *a = a.max(b);
                    }
                } else {
                    merged = Some(p.logits);
                }
            }
        }
        if let Some(m) = merged {
            if group_score >= 0.55 {
                return Ok(Some(m));
            }
            if best_group.as_ref().is_none_or(|(s, _)| group_score > *s) {
                best_group = Some((group_score, m));
            }
        }
    }
    Ok(best_group.map(|(_, m)| m))
}

fn to_box(b: &[f32; 5]) -> BoxPrompt {
    BoxPrompt { x0: b[0], y0: b[1], x1: b[2], y1: b[3], positive: b[4] == 1.0 }
}

fn predict(model: &mut Sam3, enc: &mut Encoded, operation: Operation) -> Result<Option<Vec<f32>>, String> {
    match operation {
        Operation::Prepare => {
            model.prepare_clicks(enc).map_err(|e| e.to_string())?;
            Ok(None)
        }
        Operation::Text(text) => text_logits(model, enc, &text, TEXT_THRESHOLD, false).map_err(|e| e.to_string()),
        Operation::Concept(text, main) => concept_logits(model, enc, &text, main).map_err(|e| e.to_string()),
        // (the reference score threshold, as a local Find Subject uses)
        Operation::Subject(focus) => {
            let p = model.segment_subject(enc, focus.map(|f| (f[0], f[1])), 0.5).map_err(|e| e.to_string())?;
            Ok(p.map(|p| p.logits))
        }
        Operation::Clicks(points) => {
            let clicks: Vec<_> = points.into_iter().map(|p| Click { x: p[0], y: p[1], positive: p[2] == 1.0 }).collect();
            Ok(Some(model.segment_clicks(enc, &clicks).map_err(|e| e.to_string())?.logits))
        }
        Operation::Boxes(points, boxes) => {
            let clicks: Vec<_> = points.into_iter().map(|p| Click { x: p[0], y: p[1], positive: p[2] == 1.0 }).collect();
            let boxes: Vec<_> = boxes.iter().map(to_box).collect();
            model.segment_prompt(enc, &clicks, &boxes).map_err(|e| e.to_string())
        }
    }
}

fn serve_client(stream: &mut TcpStream, dir: &Path, device: candle_core::Device) -> Result<(), String> {
    stream.set_read_timeout(Some(Duration::from_secs(10 * 60))).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
    let mut model: Option<Sam3> = None;
    let mut cache = None;
    let mut warming = Warming::default();
    loop {
        let frame = read_frame(stream, CONTROL_LIMIT).map_err(|e| e.to_string())?;
        // a request: the warm-up stops after the part it is on
        warming.pause();
        let request: Request = serde_json::from_slice(&frame).map_err(|e| e.to_string())?;
        request.validate()?;
        let rgb = read_frame(stream, request.width * request.height * 3).map_err(|e| e.to_string())?;
        if rgb.len() != request.width * request.height * 3 {
            return Err("invalid RGB payload".into());
        }
        let started = std::time::Instant::now();
        let result = (|| {
            if model.is_none() {
                // Core ML when its conversion is beside the model folder (issue #268), else candle on Metal
                let m = Sam3::load_with(dir, device.clone(), crate::Runtime::Automatic).map_err(|e| e.to_string())?;
                eprintln!("SAM3 loaded on {}", m.backend());
                model = Some(m);
            }
            let m = model.as_mut().ok_or("SAM model unavailable")?;
            let mut temporary = None;
            if request.width > 0 {
                let encoded = m.encode(&rgb, request.width, request.height).map_err(|e| e.to_string())?;
                if request.temporary {
                    temporary = Some(encoded);
                } else {
                    cache = Some(encoded);
                }
            }
            let enc = if request.temporary { temporary.as_mut() } else { cache.as_mut() }.ok_or("SAM image cache empty")?;
            predict(m, enc, request.operation)
        })();
        eprintln!(
            "SAM3 Metal request elapsed={:.3}s image={}x{} detail={} success={}",
            started.elapsed().as_secs_f64(),
            request.width,
            request.height,
            request.temporary,
            result.is_ok()
        );
        let response = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
        write_frame(stream, &response).map_err(|e| e.to_string())?;
        if result.is_err() {
            return Err("SAM inference failed; session released".into());
        }
        // waiting for the next request: plan Core ML's parts not run yet
        warming.resume(model.as_ref().and_then(Sam3::warm_up));
    }
}

/// Core ML's warm-up between requests (issue #268): one at a time, started after a reply, stopped between parts when
/// the next request comes (and when the session ends), so a request never waits for more than the part it is on.
#[derive(Default)]
struct Warming {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Warming {
    fn pause(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn resume(&mut self, warm: Option<crate::WarmUp>) {
        let Some(warm) = warm.filter(|w| !w.done()) else { return };
        if self.thread.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.stop = stop.clone();
        let spawned = std::thread::Builder::new().name("sam3-warm-up".into()).spawn(move || {
            let t = std::time::Instant::now();
            match warm.run(&stop) {
                Ok(()) => eprintln!("SAM3 Core ML warm-up: {:.1}s{}", t.elapsed().as_secs_f64(), if warm.done() { ", done" } else { "" }),
                Err(e) => eprintln!("SAM3 Core ML warm-up failed: {e}"),
            }
        });
        self.thread = spawned.ok();
    }
}

impl Drop for Warming {
    fn drop(&mut self) {
        self.pause();
    }
}

fn serve_connections<I, C, H, S>(incoming: I, mut handle_client: H, mut retry_sleep: S)
where
    I: IntoIterator<Item = io::Result<C>>,
    H: FnMut(&mut C) -> Result<(), String>,
    S: FnMut(Duration),
{
    for connection in incoming {
        let mut stream = match connection {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("SAM3 accept failed: {error}");
                retry_sleep(ACCEPT_RETRY_DELAY);
                continue;
            }
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle_client(&mut stream)));
        match result {
            Ok(Err(error)) => eprintln!("SAM3 session closed: {error}"),
            Err(_) => eprintln!("SAM3 session panicked; model released"),
            Ok(Ok(())) => {}
        }
    }
}

pub fn serve(address: SocketAddr, dir: &Path, device: candle_core::Device) -> Result<(), String> {
    if !address.ip().is_loopback() || !device.is_metal() {
        return Err("SAM worker requires a loopback address and a Metal device".into());
    }
    if !crate::is_model_dir(dir) {
        return Err("SAM model files are missing".into());
    }
    let listener = TcpListener::bind(address).map_err(|e| e.to_string())?;
    eprintln!("SAM3 worker listening on {address}; device=Metal; idle unload=600s");
    serve_connections(listener.incoming(), |stream| serve_client(stream, dir, device.clone()), std::thread::sleep);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept_error<T>() -> io::Result<T> {
        Err(io::Error::new(io::ErrorKind::ConnectionAborted, "injected accept failure"))
    }

    #[test]
    fn sam_accept_error_before_client_keeps_serving() {
        let mut handled = Vec::new();
        serve_connections(
            [accept_error(), Ok(1_u8)],
            |stream| {
                handled.push(*stream);
                Ok(())
            },
            |_| {},
        );

        assert_eq!(handled, [1]);
    }

    #[test]
    fn sam_accept_error_between_clients_keeps_serving() {
        let mut handled = Vec::new();
        serve_connections(
            [Ok(1_u8), accept_error(), Ok(2_u8)],
            |stream| {
                handled.push(*stream);
                Ok(())
            },
            |_| {},
        );

        assert_eq!(handled, [1, 2]);
    }

    #[test]
    fn sam_accept_repeated_errors_back_off() {
        let mut handled = Vec::new();
        let mut delays = Vec::new();
        serve_connections(
            [accept_error(), accept_error(), Ok(1_u8)],
            |stream| {
                handled.push(*stream);
                Ok(())
            },
            |delay| delays.push(delay),
        );

        assert_eq!(handled, [1]);
        assert_eq!(delays, [Duration::from_millis(100), Duration::from_millis(100)]);
    }

    #[test]
    fn sam_accept_client_failure_keeps_serving() {
        let mut handled = Vec::new();
        let mut delays = Vec::new();
        serve_connections(
            [Ok(1_u8), Ok(2_u8)],
            |stream| {
                handled.push(*stream);
                if *stream == 1 { Err("injected client failure".into()) } else { Ok(()) }
            },
            |delay| delays.push(delay),
        );

        assert_eq!(handled, [1, 2]);
        assert!(delays.is_empty());
    }

    #[test]
    fn sam_accept_client_panic_keeps_serving() {
        let mut handled = Vec::new();
        serve_connections(
            [Ok(1_u8), Ok(2_u8)],
            |stream| {
                handled.push(*stream);
                if *stream == 1 {
                    std::panic::resume_unwind(Box::new("injected client panic"));
                }
                Ok(())
            },
            |_| {},
        );

        assert_eq!(handled, [1, 2]);
    }
}
