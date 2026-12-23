//! `simulate [first] [count] [threads] [seconds] [failures]` runs many worlds, until the time is up or so many failed;
//! `simulate --replay <seed>` shows one.

use ottili_files_sim::world::{run, Plan};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

fn one(seed: u64, plan: Plan) -> Result<(), String> {
    catch_unwind(AssertUnwindSafe(|| run(seed, plan))).unwrap_or_else(|_| Err(format!("seed {seed}: it panicked")))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--replay") {
        let seed = args.get(1).and_then(|arg| arg.parse().ok()).expect("--replay <seed>");
        let plan = Plan { talk: true, ..Plan::of(seed) };
        println!("{plan:?}");
        match one(seed, plan) { Ok(()) => println!("all well"), Err(why) => { println!("{why}"); std::process::exit(1); } }
        return;
    }
    let number = |at: usize, or: u64| args.get(at).and_then(|arg| arg.parse().ok()).unwrap_or(or);
    let (first, count, threads, seconds, enough) = (number(0, 0), number(1, 10_000), number(2, 2), number(3, u64::MAX), number(4, 20) as usize);
    std::panic::set_hook(Box::new(|_| {}));
    let (next, made, failed, began) = (AtomicU64::new(first), AtomicU64::new(0), Mutex::new(Vec::new()), Instant::now());
    let at: Vec<Mutex<Option<(u64, Instant)>>> = (0..threads).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for mine in &at {
            scope.spawn(|| loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed >= first + count || began.elapsed().as_secs() >= seconds || failed.lock().expect("no panic in here").len() >= enough { break *mine.lock().expect("no panic in here") = None; }
                *mine.lock().expect("no panic in here") = Some((seed, Instant::now()));
                if let Err(why) = one(seed, Plan::of(seed)) { failed.lock().expect("no panic in here").push((Plan::of(seed).steps, why)); }
                made.fetch_add(1, Ordering::Relaxed);
            });
        }
        // A run that never ends is a finding, too.
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let running: Vec<(u64, Instant)> = at.iter().filter_map(|one| *one.lock().expect("no panic in here")).collect();
            if running.is_empty() { break; }
            if let Some((seed, _)) = running.iter().find(|(_, since)| since.elapsed().as_secs() > 120) { println!("(0 steps) seed {seed}: it does not end\n"); std::process::exit(1); }
        }
    });
    let mut failed = failed.into_inner().expect("no panic in here");
    failed.sort();
    for (steps, why) in failed.iter().take(3) { println!("({steps} steps) {why}\n"); }
    println!("{} runs from {first} in {:.1} s, {} failed: {:?}", made.into_inner(), began.elapsed().as_secs_f32(), failed.len(), failed.iter().map(|(_, why)| why.split(':').next().unwrap_or("").trim_start_matches("seed ").to_string()).collect::<Vec<_>>());
    if !failed.is_empty() { std::process::exit(1); }
}
