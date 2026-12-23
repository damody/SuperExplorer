//! Times the "Open with" lookup the context menu runs when it opens.
//!
//!   cargo run --release -p explorer-freedesktop --example open_with_bench -- FILE [FILE...]
use std::{path::PathBuf, time::Instant};

fn main() {
    let paths = std::env::args().skip(1).map(PathBuf::from).collect::<Vec<_>>();
    for round in 0..4 {
        let started = Instant::now();
        let apps = explorer_freedesktop::shell::open_with_candidates(&paths);
        println!(
            "round {round}: {} paths, {} apps, {:.3} ms",
            paths.len(),
            apps.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        if round == 1 {
            // Past the application-list cache age.
            std::thread::sleep(std::time::Duration::from_secs(6));
        }
    }
}
