use super::*;

#[test]
fn framed_messages_do_not_bleed_together() {
    let mut pipe = Vec::new();
    write_frame(&mut pipe, &Request::FeedPcm(vec![0.25, -1.0])).unwrap();
    write_frame(&mut pipe, &Request::Finish).unwrap();
    let mut input = pipe.as_slice();
    let Request::FeedPcm(pcm) = read_frame(&mut input).unwrap() else {
        panic!()
    };
    assert_eq!(pcm, [0.25, -1.0]);
    assert!(matches!(read_frame(&mut input).unwrap(), Request::Finish));
    assert!(read_frame::<Request>(&mut input).is_err());
    assert!(read_frame::<Reply>(&mut u32::MAX.to_le_bytes().as_slice()).is_err());
}

// A real child with deterministic speech-engine responses. Exercise the
// actual pipe framing, cancellation, crash and retry paths on CPU-only CI.
fn stub() -> Worker {
    const SCRIPT: &str = r#"
import sys, os, json, time
def reply(message):
    data = json.dumps(message).encode()
    sys.stdout.buffer.write(len(data).to_bytes(4, 'little') + data)
    sys.stdout.buffer.flush()
while True:
    n = int.from_bytes(sys.stdin.buffer.read(4), 'little')
    if not n: break
    cmd = json.loads(sys.stdin.buffer.read(n))
    if 'Load' in cmd:
        mode = cmd['Load']['model_path']
        cpu = cmd['Load']['force_cpu']
        if cpu: assert os.environ.get('TRANSCRIBE_BACKENDS') == 'cpu'
        if mode == 'slow_load': time.sleep(5)
        if not cpu and mode == 'load':
            reply({'Error': {'message': 'Metal unavailable'}})
            break
        reply({'Loaded': {'backend': 'cpu' if cpu else 'metal', 'supports_streaming': True, 'low_latency': not cpu}})
    elif 'Begin' in cmd:
        vad = cmd['Begin']['filter_silence']
        samples = 0
        reply('Ack')
    elif 'FeedPcm' in cmd:
        assert 0 < len(cmd['FeedPcm']) <= 1600
        samples += len(cmd['FeedPcm'])
        reply('RetryWithoutVad' if vad and mode == 'vad' else 'Ack')
    elif cmd == 'Finish':
        if mode == 'hang': time.sleep(5)
        if mode == 'crash' or (mode == 'finish' and not cpu):
            sys.stderr.write('x' * 16384 + 'crashed')
            sys.exit(1)
        reply({'Finished': {'text': str(samples)}})
"#;
    Worker {
        command: || {
            let mut command = Command::new("python3");
            command.args(["-I", "-c", SCRIPT]);
            Ok(command)
        },
        metal: false,
        ..Worker::default()
    }
}

#[test]
fn preloading_is_reused_and_never_begins_a_recording() {
    let mut worker = stub();
    let model = Path::new("ok");
    let vad = Some(Path::new("vad"));
    worker.preload(model, vad).unwrap();
    let pid = worker.process.as_ref().unwrap().child.id();
    worker.preload(model, vad).unwrap();
    assert!(worker.recording.is_none());
    assert!(worker.finish().is_err());
    start(&mut worker, "ok");
    assert_eq!(worker.process.as_ref().unwrap().child.id(), pid);
    assert_eq!(worker.backend(), Some("cpu"));
    worker.feed(&[0.1; 3201]).unwrap();
    assert_eq!(worker.finish().unwrap(), "3201");
    worker.preload(model, None).unwrap();
    assert_ne!(worker.process.as_ref().unwrap().child.id(), pid);
}

#[test]
fn preload_does_not_block_capture_or_cancellation() {
    let mut worker = stub();
    let model = Path::new("slow_load");
    let now = Instant::now();
    worker.preload(model, None).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(75));
        stop.store(true, Ordering::Release);
    });
    let error = worker.begin(model, None, false, &cancel).unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    assert!(now.elapsed() < Duration::from_secs(3));
    assert!(worker.process.is_none());
}

fn start(worker: &mut Worker, mode: &str) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    worker
        .begin(Path::new(mode), Some(Path::new("vad")), true, &cancel)
        .unwrap();
    cancel
}

#[test]
fn worker_crash_then_new_recording() {
    let mut worker = stub();
    start(&mut worker, "crash");
    let error = worker.finish().unwrap_err();
    assert!(error.to_string().contains("unexpectedly"));
    let diagnostic = error.root_cause().to_string();
    assert!(diagnostic.len() <= 8192 && diagnostic.ends_with("crashed"));
    assert!(worker.process.is_none());
    start(&mut worker, "ok");
    worker.feed(&[0.1; 42]).unwrap();
    assert_eq!(worker.finish().unwrap(), "42");
    let pid = worker.process.as_ref().unwrap().child.id();
    start(&mut worker, "ok");
    assert_eq!(worker.finish().unwrap(), "0");
    assert_eq!(worker.process.as_ref().unwrap().child.id(), pid);
}

#[test]
fn cancelling_between_chunks_unloads_and_skips_transcribing() {
    let mut worker = stub();
    let cancel = start(&mut worker, "ok");
    worker.feed(&[0.02; 3200]).unwrap();
    cancel.store(true, Ordering::Release);
    let token = crate::Recording {
        cancel,
        ..Default::default()
    };
    let models = crate::models::Models::new(PathBuf::new());
    let text = token
        .transcribe(&mut worker, &models, None, false, |_| {
            panic!("cancelled audio should not signal recording or transcription")
        })
        .unwrap();
    assert!(text.is_empty());
    assert!(worker.recording.is_none() && worker.process.is_none());
}

#[test]
fn cancel_interrupts_a_hung_call() {
    let mut worker = stub();
    let cancel = start(&mut worker, "hang");
    let now = Instant::now();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(75));
        cancel.store(true, Ordering::Release);
    });
    assert!(worker
        .finish()
        .unwrap_err()
        .to_string()
        .contains("cancelled"));
    assert!(now.elapsed() < Duration::from_secs(3));
    assert!(worker.process.is_none());
}

#[test]
fn metal_failures_fall_back_once_and_replay_recording() {
    for mode in ["load", "finish"] {
        let mut worker = Worker {
            metal: true,
            ..stub()
        };
        worker
            .preload(Path::new(mode), Some(Path::new("vad")))
            .unwrap();
        start(&mut worker, mode);
        assert_eq!(worker.metal, mode == "finish");
        worker.feed(&[0.1; 3200]).unwrap();
        worker.feed(&[0.3; 29]).unwrap();
        assert_eq!(worker.finish().unwrap(), "3229");
        assert!(!worker.metal);
        assert_eq!(worker.backend(), Some("cpu"));
    }
}

#[test]
fn silence_detector_error_replays_all_samples() {
    let mut worker = stub();
    start(&mut worker, "vad");
    worker.feed(&[0.0; 6400]).unwrap();
    worker.feed(&[0.1; 25]).unwrap();
    assert_eq!(worker.finish().unwrap(), "6425");
}

// Optional offline smoke check after installing the models in Perch. Supply
// absolute paths. The sample should be an English sentence, e.g. converted
// with ffmpeg -i sentence.wav -ar 16000 -ac 1 -f f32le sentence.pcm.
//
// PERCH_BIN="$PWD/target/debug/perch" PERCH_MODELS="$HOME/.perch/voice/models" \
// PERCH_SAMPLE="$PWD/sentence.pcm" cargo test -p perch-voice real_worker -- --ignored
#[test]
#[ignore = "requires a built Perch, installed speech models and a 16 kHz mono f32le speech sample"]
fn real_worker() -> Result<()> {
    let models = crate::models::Models::new(std::env::var("PERCH_MODELS")?.into());
    ensure!(
        models.installed() && models.vad_installed(),
        "Install both speech models first"
    );
    let sample = std::fs::read(std::env::var("PERCH_SAMPLE")?)?;
    ensure!(sample.len().is_multiple_of(4), "Expected f32le audio");
    let mut worker = Worker {
        command: || {
            let mut command = Command::new(std::env::var("PERCH_BIN")?);
            command.arg("--speech-worker");
            Ok(command)
        },
        ..Worker::default()
    };
    let cancel = Arc::new(AtomicBool::new(false));
    for filter in [true, false] {
        worker.begin(
            &models.asr_path(),
            Some(&models.vad_path()),
            filter,
            &cancel,
        )?;
        for bytes in sample.chunks(crate::audio::CHUNK * 4) {
            let pcm: Vec<_> = bytes
                .chunks_exact(4)
                .map(|x| f32::from_le_bytes(x.try_into().unwrap()))
                .collect();
            worker.feed(&pcm)?;
        }
        ensure!(!worker.finish()?.trim().is_empty(), "Expected a transcript");
    }
    Ok(())
}
