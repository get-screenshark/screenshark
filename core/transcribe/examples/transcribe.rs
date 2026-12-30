//! Prints the words recognized in an audio file, with their times:
//! `cargo run --release -p screenshark-transcribe --example transcribe -- <audio> [language] [models dir] [base|small]`
//! (the model is downloaded into the models folder, `./models` by default).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use screenshark_transcribe::{Model, download, transcribe};

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let audio = PathBuf::from(
        args.next()
            .ok_or("usage: transcribe <audio> [language] [models dir] [base|small]")?,
    );
    let language = args.next().filter(|l| l != "auto");
    let dir = args
        .next()
        .map_or_else(|| PathBuf::from("models"), PathBuf::from);
    let model = match args.next().as_deref() {
        Some("small") => Model::Small,
        _ => Model::Base,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let path = download(model, &dir, &cancel, |_| {})?;
    let started = std::time::Instant::now();
    let words = transcribe(model, &path, &audio, language.as_deref(), cancel, |_| {})?;
    for w in &words {
        println!("{:7.2} {:7.2}  {}", w.start, w.end, w.text);
    }
    eprintln!(
        "{} words in {:.1}s",
        words.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
