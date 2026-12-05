//! `woodshed --benchmark [tracks] [seconds]`: time the parts of the
//! multitrack engine on a made-up project, and print the results.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU32;
use std::time::{Duration, Instant};

use crate::effects::Effect;
use crate::mix::{self, Live, BLOCK};
use crate::project::{self, Output, Pool, Project, Slot, TrackKind};

const RATE: u32 = 48000;

/// Megabytes of memory in use: (the program's own, files mapped in).
fn memory() -> Option<(f64, f64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| -> Option<f64> {
        let line = status.lines().find(|l| l.starts_with(name))?;
        Some(line.split_whitespace().nth(1)?.parse::<f64>().ok()? / 1024.0)
    };
    Some((field("RssAnon:")?, field("RssFile:")?))
}

fn memory_text() -> String {
    memory().map_or("n/a".to_owned(), |(own, mapped)| format!("{own:.0} MB own + {mapped:.0} MB of mapped files"))
}

fn timed<T>(work: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let result = work();
    (result, start.elapsed())
}

/// A track's worth of test audio: a few drifting tones and some noise.
fn tone(index: usize, seconds: f64) -> Vec<f32> {
    let frames = (seconds * RATE as f64) as usize;
    let base = 55.0 * 2f64.powf(index as f64 * 7.0 / 12.0 % 4.0);
    let mut noise = 0x2545F491u32.wrapping_mul(index as u32 + 1);
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f64 / RATE as f64;
        let beat = (t * (1.0 + index as f64 * 0.13)).fract();
        let envelope = (1.0 - beat).powi(3);
        let tone = (std::f64::consts::TAU * base * t).sin() + 0.5 * (std::f64::consts::TAU * base * 2.01 * t).sin();
        noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
        let hiss = (noise >> 8) as f64 / (1u32 << 24) as f64 - 0.5;
        let s = ((tone * envelope + hiss * 0.05) * 0.2) as f32;
        out.extend([s, s * 0.8]);
    }
    out
}

fn build_project(dir: &Path, tracks: usize, seconds: f64) -> Result<(PathBuf, Project), String> {
    let path = dir.join("bench.woodshed");
    let mut project = Project { sample_rate: RATE, ..Project::default() };
    let reverb = project.add_bus();
    let echo = project.add_bus();
    project.buses[0].strip.effects.push(Slot { effect: Effect::KINDS[5], enabled: true });
    project.buses[1].strip.effects.push(Slot { effect: Effect::KINDS[4], enabled: true });
    project.master.effects.push(Slot { effect: Effect::KINDS[3], enabled: true });
    for index in 0..tracks {
        let file = project::new_media_path(&path, "tone")?;
        project::write_wav(&file, RATE, &tone(index, seconds))?;
        let id = project.add_track(TrackKind::Audio);
        project.add_clip(id, &file, 0.0, seconds);
        let lane = project.track_mut(id).unwrap();
        lane.strip.effects.push(Slot { effect: Effect::KINDS[1], enabled: true });
        lane.strip.effects.push(Slot { effect: Effect::KINDS[3], enabled: true });
        lane.strip.volume_db = -12.0;
        lane.strip.pan = (index as f32 / tracks.max(2) as f32) * 1.6 - 0.8;
        lane.output = match index % 4 {
            0 => Output::Bus(reverb),
            1 => Output::Bus(echo),
            _ => Output::Master,
        };
    }
    project.save(&path)?;
    Ok((path, project))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let tracks = args.first().and_then(|a| a.parse::<usize>().ok()).unwrap_or(16).clamp(1, 256);
    let seconds = args.get(1).and_then(|a| a.parse::<f64>().ok()).unwrap_or(120.0).clamp(5.0, 3600.0);
    let cores = project::threads();
    let dir = std::env::temp_dir().join(format!("woodshed-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    println!("woodshed benchmark: {tracks} tracks of {seconds:.0} s at {RATE} Hz, {cores} threads available");
    println!("each track: EQ + compressor; a reverb bus, a delay bus, a compressor on the master");
    let (made, took) = timed(|| build_project(&dir, tracks, seconds));
    let (path, project) = made?;
    println!("(made the test files in {:.1} s)", took.as_secs_f64());
    let megabytes = tracks as f64 * seconds * RATE as f64 * 8.0 / 1e6;
    println!();
    println!("opening the project's audio ({megabytes:.0} MB of float WAV)");
    println!("  at rest                 {}", memory_text());
    let load = |mut pool: Pool| {
        let (_, took) = timed(|| pool.load_all(&project, None, &AtomicU32::new(0)));
        (pool, took)
    };
    let (streamed, took) = load(Pool::streaming(RATE, &path));
    println!("  streamed from disk      {:7.2} s   {}", took.as_secs_f64(), memory_text());
    let (in_memory, took) = load(Pool::new(RATE));
    println!("  decoded into memory     {:7.2} s   {}", took.as_secs_f64(), memory_text());

    println!();
    println!("mixdown of the whole project (speed is against real time)");
    let mut reference = Vec::new();
    for (name, pool, threads) in [("in memory, 1 thread", &in_memory, 1), ("in memory, all threads", &in_memory, cores), ("streamed, 1 thread", &streamed, 1), ("streamed, all threads", &streamed, cores)] {
        let (mix, took) = timed(|| mix::render_with(&project, pool, threads));
        println!("  {name:<23} {:7.2} s   {:6.1}x", took.as_secs_f64(), mix.len() as f64 / 2.0 / RATE as f64 / took.as_secs_f64());
        if reference.is_empty() {
            reference = mix;
        } else if reference != mix {
            return Err("the mixdowns differ".into());
        }
    }
    drop(reference);
    drop(in_memory);

    println!();
    let deadline = BLOCK as f64 / RATE as f64 * 1000.0;
    println!("live mixer, one audio thread, blocks of {BLOCK} frames (a block must take under {deadline:.2} ms)");
    let (mut live, took) = timed(|| Live::build(&project, &streamed, None));
    println!("  preparing a mixer after an edit      {:8.3} ms", took.as_secs_f64() * 1000.0);
    let (_, took) = timed(|| {
        let mut next = Live::build(&project, &streamed, Some(&project));
        next.adopt(&mut live);
        live = next;
    });
    println!("  ... taking over the running effects  {:8.3} ms", took.as_secs_f64() * 1000.0);
    let frames = live.frames().min(60 * RATE as usize);
    let mut block = vec![[0.0f32; 2]; BLOCK];
    let mut times: Vec<f64> = Vec::with_capacity(frames / BLOCK);
    for pos in (0..frames - BLOCK).step_by(BLOCK) {
        let start = Instant::now();
        live.process(pos as i64, &mut block, 1);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    let at = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
    println!("  per block: mean {mean:.3} ms, median {:.3} ms, 99th percentile {:.3} ms, worst {:.3} ms", at(0.5), at(0.99), at(1.0));
    println!("  that is {:.1}x real time on average, and {:.0}% of the deadline at worst", deadline / mean, at(1.0) / deadline * 100.0);
    let late = times.iter().filter(|t| **t > deadline).count();
    println!("  blocks over the deadline: {late} of {}", times.len());
    drop(live);
    drop(streamed);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
