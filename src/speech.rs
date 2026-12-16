//! Voice capture and streaming STT, inspired by Momor's independent audio lanes.
//! Capture is local, explicitly initiated and bounded. Only the selected audio
//! sources are sent to the configured transcription provider.
use async_tungstenite::{
    tokio::connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Message},
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const RATE: u32 = 16_000;
const MAX_QUEUE: usize = RATE as usize * 2;
const MAX_SEGMENTS: usize = 60;
const MAX_DURATION: Duration = Duration::from_secs(60);
const SEND_INTERVAL: Duration = Duration::from_millis(100);
const ENDPOINT: &str = "wss://api.deepgram.com/v1/listen?encoding=linear16&sample_rate=16000&channels=1&model=nova-3&language=pt-BR&interim_results=true&smart_format=true&endpointing=100&utterance_end_ms=1000";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Microphone,
    System,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Microphone => "Você",
            Self::System => "Interlocutor",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SpeechEvent {
    Partial(String),
    Final(String),
    TurnEnd,
}

fn parse_event(text: &str) -> Option<SpeechEvent> {
    if text.len() > 128 * 1024 {
        return None;
    }
    let value: Value = serde_json::from_str(text).ok()?;
    match value.get("type")?.as_str()? {
        "UtteranceEnd" => Some(SpeechEvent::TurnEnd),
        "Results" => {
            let transcript = value
                .pointer("/channel/alternatives/0/transcript")?
                .as_str()?;
            let transcript: String = transcript
                .chars()
                .filter(|c| !c.is_control())
                .take(2_000)
                .collect();
            if transcript.trim().is_empty() {
                return None;
            }
            if value["is_final"] == true {
                Some(SpeechEvent::Final(transcript))
            } else {
                Some(SpeechEvent::Partial(transcript))
            }
        }
        _ => None,
    }
}

struct Resampler {
    rate: u64,
    phase: u64,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        Self {
            rate: u64::from(rate.max(1)),
            phase: 0,
        }
    }

    fn push(&mut self, sample: i16, out: &mut VecDeque<i16>) {
        self.phase += u64::from(RATE);
        while self.phase >= self.rate {
            self.phase -= self.rate;
            if out.len() == MAX_QUEUE {
                out.pop_front();
            }
            out.push_back(sample);
        }
    }
}

type Queue = Arc<Mutex<VecDeque<i16>>>;

fn input_stream<T: cpal::SizedSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    rate: u32,
    channels: usize,
    queue: Queue,
    failed: Arc<AtomicBool>,
    convert: impl Fn(&T) -> f32 + Send + 'static,
) -> Result<cpal::Stream, String> {
    let mut resampler = Resampler::new(rate);
    device
        .build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if let Ok(mut samples) = queue.try_lock() {
                    for frame in data.chunks_exact(channels) {
                        let mono = frame.iter().map(&convert).sum::<f32>() / channels as f32;
                        let pcm = (mono.clamp(-1.0, 1.0) * 32767.0) as i16;
                        resampler.push(pcm, &mut samples);
                    }
                }
            },
            move |_| failed.store(true, Ordering::Release),
            None,
        )
        .map_err(|e| format!("Não foi possível abrir o áudio: {e}"))
}

fn capture(source: Source, queue: Queue, failed: Arc<AtomicBool>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let device = match source {
        Source::Microphone => host.default_input_device(),
        Source::System => host.default_output_device(),
    }
    .ok_or("Dispositivo de áudio indisponível.")?;
    let supported = match source {
        Source::Microphone => device.default_input_config(),
        Source::System => device.default_output_config(),
    }
    .map_err(|e| format!("Configuração de áudio indisponível: {e}"))?;
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels());
    if channels == 0 || !(8_000..=384_000).contains(&rate) {
        return Err("Formato de áudio inválido.".into());
    }
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let stream = match format {
        cpal::SampleFormat::F32 => {
            input_stream::<f32>(&device, &config, rate, channels, queue, failed, |v| *v)
        }
        cpal::SampleFormat::I16 => {
            input_stream::<i16>(&device, &config, rate, channels, queue, failed, |v| {
                f32::from(*v) / 32768.0
            })
        }
        cpal::SampleFormat::U16 => {
            input_stream::<u16>(&device, &config, rate, channels, queue, failed, |v| {
                (f32::from(*v) - 32768.0) / 32768.0
            })
        }
        _ => return Err("Formato de áudio não suportado.".into()),
    }?;
    stream.play().map_err(|e| format!("Falha no áudio: {e}"))?;
    Ok(stream)
}

fn drain_pcm(queue: &Queue) -> Result<Vec<u8>, String> {
    let mut samples = queue.lock().map_err(|_| "Fila de áudio indisponível.")?;
    Ok(samples.drain(..).flat_map(i16::to_le_bytes).collect())
}

enum Update {
    Event(Source, SpeechEvent),
    Error(Source, String),
}

async fn transcribe(
    source: Source,
    key: &str,
    stop: &AtomicBool,
    updates: &Sender<Update>,
) -> Result<(), String> {
    let mut request = ENDPOINT
        .into_client_request()
        .map_err(|_| "Endpoint STT inválido.")?;
    let mut header =
        HeaderValue::from_str(&format!("Token {key}")).map_err(|_| "Chave Deepgram inválida.")?;
    header.set_sensitive(true);
    request.headers_mut().insert("Authorization", header);
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(10), connect_async(request))
        .await
        .map_err(|_| "Tempo de conexão STT excedido.")?
        .map_err(|_| "Não foi possível autenticar/conectar ao Deepgram.")?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let queue = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_QUEUE)));
    let failed = Arc::new(AtomicBool::new(false));
    let stream = capture(source, queue.clone(), failed.clone())?;
    let mut tick = tokio::time::interval(SEND_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut closing = None;
    loop {
        if failed.load(Ordering::Acquire) {
            return Err("O dispositivo de áudio interrompeu a captura.".into());
        }
        tokio::select! {
            _ = tick.tick() => {
                if stop.load(Ordering::Acquire) && closing.is_none() {
                    stream.pause().map_err(|_| "Falha ao pausar áudio.")?;
                    let bytes = drain_pcm(&queue)?;
                    if !bytes.is_empty() {
                        tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Binary(bytes.into())))
                            .await.map_err(|_| "Tempo de envio excedido.")?
                            .map_err(|_| "Conexão de áudio interrompida.")?;
                    }
                    tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Text(json!({"type":"CloseStream"}).to_string().into())))
                        .await.map_err(|_| "Tempo de finalização excedido.")?
                        .map_err(|_| "Falha finalizando STT.")?;
                    closing = Some(Instant::now());
                } else if closing.is_none() {
                    let bytes = drain_pcm(&queue)?;
                    if !bytes.is_empty() {
                        tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Binary(bytes.into())))
                            .await.map_err(|_| "Tempo de envio excedido.")?
                            .map_err(|_| "Conexão de áudio interrompida.")?;
                    }
                }
                if closing.is_some_and(|at| at.elapsed() >= Duration::from_secs(3)) {
                    break;
                }
            }
            message = socket.next() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        if let Some(event) = parse_event(&text) {
                            if updates.send(Update::Event(source, event)).is_err() {
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        if closing.is_none() {
                            return Err("O serviço de transcrição encerrou a sessão.".into());
                        }
                        break;
                    }
                    Some(Err(_)) => return Err("Conexão STT interrompida.".into()),
                    _ => {}
                }
            }
        }
    }
    drop(stream);
    Ok(())
}

struct RawMode;
impl Drop for RawMode {
    fn drop(&mut self) {
        if let Err(err) = crossterm::terminal::disable_raw_mode() {
            eprintln!("Falha restaurando terminal: {err}");
        }
    }
}

/// Record one bounded local session. System audio is opt-in and labeled separately.
/// Only final segments are returned to the caller; partials are display-only.
pub fn listen(include_system: bool) -> Result<String, String> {
    let key = std::env::var("DEEPGRAM_API_KEY")
        .map_err(|_| "Configure DEEPGRAM_API_KEY no ambiente local.")?;
    if key.trim().is_empty() || key.len() > 1024 {
        return Err("Chave Deepgram ausente ou inválida.".into());
    }
    let sources = if include_system {
        vec![Source::Microphone, Source::System]
    } else {
        vec![Source::Microphone]
    };
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    crossterm::terminal::enable_raw_mode().map_err(|_| "Terminal interativo necessário.")?;
    let _raw = RawMode;
    println!("Esc = parar e revisar; Ctrl+C = descartar. Limite: 60 s.\r");
    std::thread::scope(|scope| {
        for source in sources {
            let tx = tx.clone();
            let stop = stop.clone();
            let key = &key;
            scope.spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| "Runtime STT indisponível.".to_owned())
                    .and_then(|runtime| runtime.block_on(transcribe(source, key, &stop, &tx)));
                if let Err(error) = result {
                    if tx.send(Update::Error(source, error)).is_err() {
                        eprintln!("Canal STT encerrado.\r");
                    }
                }
            });
        }
        drop(tx);
        let started = Instant::now();
        let mut segments = VecDeque::new();
        let mut cancelled = false;
        let mut failure = None;
        loop {
            if started.elapsed() >= MAX_DURATION {
                stop.store(true, Ordering::Release);
            }
            if crossterm::event::poll(Duration::from_millis(20)).unwrap_or(false) {
                match crossterm::event::read() {
                    Ok(crossterm::event::Event::Key(key)) => {
                        use crossterm::event::{KeyCode, KeyModifiers};
                        if key.code == KeyCode::Esc {
                            stop.store(true, Ordering::Release);
                        }
                        if key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            cancelled = true;
                            stop.store(true, Ordering::Release);
                        }
                    }
                    Err(_) => {
                        cancelled = true;
                        stop.store(true, Ordering::Release);
                    }
                    _ => {}
                }
            }
            match rx.recv_timeout(Duration::from_millis(30)) {
                Ok(Update::Event(source, SpeechEvent::Partial(text))) => {
                    if !cancelled {
                        println!("[{} · parcial] {text}\r", source.label());
                    }
                }
                Ok(Update::Event(source, SpeechEvent::Final(text))) => {
                    if !cancelled {
                        println!("[{}] {text}\r", source.label());
                        if segments.len() == MAX_SEGMENTS {
                            segments.pop_front();
                        }
                        segments.push_back((source, text));
                    }
                }
                Ok(Update::Event(_, SpeechEvent::TurnEnd)) => {}
                Ok(Update::Error(source, error)) => {
                    failure = Some(format!("{}: {error}", source.label()));
                    stop.store(true, Ordering::Release);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if cancelled {
            return Err("Transcrição descartada.".into());
        }
        if let Some(error) = failure {
            return Err(error);
        }
        let mut result = String::new();
        let mut previous = None;
        for (source, text) in segments {
            if previous != Some(source) {
                if !result.is_empty() {
                    result.push('\n');
                }
                result.push_str(source.label());
                result.push_str(": ");
            } else {
                result.push(' ');
            }
            result.push_str(&text);
            previous = Some(source);
        }
        if result.is_empty() {
            return Err("Nenhuma fala final reconhecida.".into());
        }
        Ok(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_partial_final_and_turn_events() {
        assert_eq!(
            parse_event(
                r#"{"type":"Results","is_final":false,"channel":{"alternatives":[{"transcript":"olá"}]}}"#
            ),
            Some(SpeechEvent::Partial("olá".into()))
        );
        assert_eq!(
            parse_event(
                r#"{"type":"Results","is_final":true,"channel":{"alternatives":[{"transcript":"olá"}]}}"#
            ),
            Some(SpeechEvent::Final("olá".into()))
        );
        assert_eq!(
            parse_event(r#"{"type":"UtteranceEnd"}"#),
            Some(SpeechEvent::TurnEnd)
        );
        assert_eq!(parse_event("invalid"), None);
    }

    #[test]
    fn resamples_across_callback_boundaries_without_growing_unbounded() {
        let mut resampler = Resampler::new(48_000);
        let mut samples = VecDeque::new();
        for n in 0..480 {
            resampler.push(n, &mut samples);
        }
        assert_eq!(samples.len(), 160);
        assert_eq!(samples.front(), Some(&2));
        for _ in 0..(MAX_QUEUE * 6) {
            resampler.push(123, &mut samples);
        }
        assert_eq!(samples.len(), MAX_QUEUE);
        assert_eq!(samples.back(), Some(&123));
    }

    #[test]
    fn pcm_is_little_endian() {
        let queue = Arc::new(Mutex::new(VecDeque::from([1i16, -2])));
        assert_eq!(drain_pcm(&queue).unwrap(), [1, 0, 254, 255]);
        assert!(drain_pcm(&queue).unwrap().is_empty());
    }
}
