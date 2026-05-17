//! `cairn` command-line tool.
//!
//! A thin driver over the library for exploring it by hand. Because the store is
//! an in-process value, the key/value commands run a *script* of operations
//! against a fresh store in one invocation rather than persisting a directory
//! across runs; that keeps the tool honest about what the engine is (a small
//! embeddable library) while still exercising the whole write/flush/compact/scan
//! path. The `window` command drives the telemetry side, and `hexdump` dumps a
//! file's bytes through the shared formatter.
//!
//! Usage:
//! ```text
//!   cairn version
//!   cairn kv <script-file>      # run put/get/del/scan/flush/compact/stats lines
//!   cairn window <span> t:v ...  # feed (timestamp,value) samples, print rollups
//!   cairn hexdump <file>         # hex + ascii dump of a file
//!   cairn demo                   # a scripted demonstration
//! ```

use std::process::ExitCode;

use cairn::aggregate::{summarize, WindowStats};
use cairn::downsample::downsample;
use cairn::hexdump::hexdump;
use cairn::histogram::Histogram;
use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::pretty::{stats_summary, window_summary};
use cairn::window::SlidingWindow;
use cairn::Store;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("help");
    let rest = &args[2.min(args.len())..];
    let result = match cmd {
        "version" => {
            println!("cairn {}", cairn::VERSION);
            Ok(())
        }
        "kv" => cmd_kv(rest),
        "window" => cmd_window(rest),
        "hexdump" => cmd_hexdump(rest),
        "demo" => cmd_demo(),
        _ => {
            print_usage();
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("cairn: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    eprintln!("usage: cairn <version|kv <script>|window <span> t:v...|hexdump <file>|demo>");
}

/// Run a newline-delimited key/value command script against a fresh store.
fn cmd_kv(rest: &[String]) -> Result<(), String> {
    let path = rest.first().ok_or("kv needs a script file")?;
    let text = std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))?;
    let mut store = Store::open(Options::small().with_memtable_budget(4096).with_block_size(64));
    for (lineno, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Err(e) = run_kv_line(&mut store, line) {
            return Err(format!("line {}: {e}", lineno + 1));
        }
    }
    Ok(())
}

fn run_kv_line(store: &mut Store, line: &str) -> Result<(), String> {
    let mut parts = line.split_whitespace();
    let op = parts.next().unwrap_or("");
    let err = |e: cairn::Error| e.to_string();
    match op {
        "put" => {
            let k = parts.next().ok_or("put needs a key")?;
            let v = parts.next().ok_or("put needs a value")?;
            store.put(k, v.as_bytes().to_vec()).map_err(err)?;
        }
        "get" => {
            let k = parts.next().ok_or("get needs a key")?;
            match store.get(k.as_bytes()).map_err(err)? {
                Some(v) => println!("{k} = {}", String::from_utf8_lossy(&v)),
                None => println!("{k} = <none>"),
            }
        }
        "del" => {
            let k = parts.next().ok_or("del needs a key")?;
            store.delete(k).map_err(err)?;
        }
        "scan" => {
            let range = match parts.next() {
                Some(prefix) => KeyRange::prefix(prefix),
                None => KeyRange::all(),
            };
            for (k, v) in store.scan(range).map_err(err)? {
                println!(
                    "  {} = {}",
                    String::from_utf8_lossy(k.as_bytes()),
                    String::from_utf8_lossy(v.bytes())
                );
            }
        }
        "flush" => store.flush().map_err(err)?,
        "compact" => store.compact().map_err(err)?,
        "stats" => print!("{}", stats_summary(&store.stats())),
        other => return Err(format!("unknown command {other:?}")),
    }
    Ok(())
}

/// Feed `t:v` samples into a sliding window and print its rollups.
fn cmd_window(rest: &[String]) -> Result<(), String> {
    let span: u64 = rest
        .first()
        .ok_or("window needs a span")?
        .parse()
        .map_err(|_| "span must be a number")?;
    let mut win = SlidingWindow::new(4096, span);
    let mut hist = Histogram::new(0, 500, 10);
    for tok in &rest[1..] {
        let (t, v) = tok.split_once(':').ok_or_else(|| format!("bad sample {tok:?}, want t:v"))?;
        let ts: u64 = t.parse().map_err(|_| "timestamp must be a number")?;
        let value: i64 = v.parse().map_err(|_| "value must be a number")?;
        win.admit(ts, value);
        hist.record(value);
    }
    print!("{}", window_summary(&win));
    let stats: WindowStats = summarize(&win.ticks());
    println!("min {}  max {}  p50 {}", stats.min, stats.max, hist.quantile(0.5));
    let buckets = downsample(&win.entries(), span.max(1) / 4 + 1);
    println!("downsampled into {} bucket(s)", buckets.len());
    Ok(())
}

/// Dump a file's bytes as hex + ASCII.
fn cmd_hexdump(rest: &[String]) -> Result<(), String> {
    let path = rest.first().ok_or("hexdump needs a file")?;
    let bytes = std::fs::read(path).map_err(|e| format!("reading {path}: {e}"))?;
    print!("{}", hexdump(&bytes));
    Ok(())
}

/// A self-contained demonstration of the store and the telemetry window.
fn cmd_demo() -> Result<(), String> {
    let err = |e: cairn::Error| e.to_string();
    let mut store = Store::open(Options::small().with_memtable_budget(1 << 16).with_block_size(64));
    for i in 0..50u32 {
        store.put(format!("item:{i:03}"), format!("value-{i}")).map_err(err)?;
    }
    store.flush().map_err(err)?;
    store.delete("item:007").map_err(err)?;
    println!("item:007 -> {:?}", store.get(b"item:007").map_err(err)?);
    println!("item:042 -> {:?}", store.get(b"item:042").map_err(err)?);
    let rows = store.scan(KeyRange::prefix("item:01")).map_err(err)?;
    println!("prefix item:01 has {} rows", rows.len());
    print!("{}", stats_summary(&store.stats()));

    let mut win = SlidingWindow::new(256, 100);
    let mut state = 0x1234_5678u64;
    for ts in 0..80u64 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let v = ((state >> 40) % 300) as i64;
        win.admit(ts, v);
    }
    print!("{}", window_summary(&win));
    Ok(())
}
