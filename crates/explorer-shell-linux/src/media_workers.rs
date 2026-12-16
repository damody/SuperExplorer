//! Small bounded worker pools for icon and thumbnail requests. Icons and thumbnails use separate
//! pools so a slow external thumbnailer never delays row icons.

use std::sync::OnceLock;

use crossbeam_channel::{Sender, unbounded};

type Job = Box<dyn FnOnce() + Send + 'static>;

struct Pool {
    jobs: Sender<Job>,
}

impl Pool {
    fn start(name: &'static str, threads: usize) -> Self {
        let (jobs, receiver) = unbounded::<Job>();
        for index in 0..threads.max(1) {
            let receiver = receiver.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("{name}-{index}"))
                .spawn(move || {
                    while let Ok(job) = receiver.recv() {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                            tracing::error!(pool = name, "media worker job panicked");
                        }
                    }
                });
            if let Err(error) = spawned {
                tracing::error!(pool = name, %error, "failed to start media worker");
            }
        }
        Self { jobs }
    }
}

fn icon_pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::start("shell-linux-icon", 2))
}

fn thumbnail_pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let limit = explorer_common::RoadmapLimits::default().thumbnail_concurrency;
        // Each decode may allocate up to 256 MiB; four keeps the worst case bounded.
        Pool::start("shell-linux-thumbnail", limit.clamp(1, 4))
    })
}

/// Queues an icon job. Returns `false` when the pool has shut down.
pub(crate) fn spawn_icon(job: impl FnOnce() + Send + 'static) -> bool {
    icon_pool().jobs.send(Box::new(job)).is_ok()
}

/// Queues a thumbnail job. Returns `false` when the pool has shut down.
pub(crate) fn spawn_thumbnail(job: impl FnOnce() + Send + 'static) -> bool {
    thumbnail_pool().jobs.send(Box::new(job)).is_ok()
}
