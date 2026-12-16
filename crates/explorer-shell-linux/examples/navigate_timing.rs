//! Times `Navigate` on a local folder through `LinuxShellService`: first batch and terminal.
//!
//!     cargo run --release -p explorer-shell-linux --example navigate_timing -- <folder> [runs]

#[cfg(target_os = "linux")]
fn main() {
    use std::time::{Duration, Instant};

    use explorer_model::{
        ExplorerCommand, ExplorerEvent, ExplorerService, Generation, LocationDescriptor,
        RequestContext, TabId,
    };

    let mut args = std::env::args().skip(1);
    let Some(folder) = args.next() else {
        eprintln!("usage: navigate_timing <folder> [runs]");
        std::process::exit(2);
    };
    let runs = args
        .next()
        .and_then(|runs| runs.parse().ok())
        .unwrap_or(5_u32);
    let service = explorer_shell_linux::LinuxShellService::start().expect("start service");
    for run in 1..=runs {
        let context = RequestContext::new(TabId::new(), Generation::new(u64::from(run)));
        let started = Instant::now();
        service
            .submit(ExplorerCommand::Navigate {
                context,
                location: LocationDescriptor::file_system(&folder),
            })
            .expect("submit");
        let mut first_batch = None;
        let mut entries = 0_usize;
        loop {
            match service.try_recv().expect("service alive") {
                Some(ExplorerEvent::DirectoryBatch { entries: batch, .. }) => {
                    first_batch.get_or_insert_with(|| started.elapsed());
                    entries += batch.len();
                }
                Some(event) if event.is_terminal() => {
                    let first = first_batch.unwrap_or_default();
                    println!(
                        "run {run}: entries={entries} first_batch_ms={:.1} terminal_ms={:.1} terminal={}",
                        first.as_secs_f64() * 1_000.0,
                        started.elapsed().as_secs_f64() * 1_000.0,
                        matches!(event, ExplorerEvent::DirectoryFinished { .. }),
                    );
                    break;
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_micros(200)),
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
