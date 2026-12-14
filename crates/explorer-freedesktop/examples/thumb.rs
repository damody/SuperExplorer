//! Generates freedesktop thumbnails for files and saves them for inspection:
//! `cargo run -p explorer-freedesktop --example thumb -- OUT_DIR FILE...`.

#[cfg(unix)]
mod unix {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use explorer_freedesktop::mime::MimeDatabase;
    use explorer_freedesktop::thumbnail;

    pub fn main() {
        let mut args = std::env::args().skip(1);
        let output = PathBuf::from(args.next().expect("output directory"));
        for (index, file) in args.enumerate() {
            let path = Path::new(&file);
            let (mime, _) = MimeDatabase::global().type_for_path(path);
            let started = Instant::now();
            match thumbnail::load_or_generate(path, &mime, 256, Duration::from_secs(10)) {
                Ok((image, origin)) => {
                    let target = output.join(format!("thumb_{index}.png"));
                    image.save(&target).expect("save thumbnail");
                    println!(
                        "{file} [{mime}] {:?} {}x{} in {:?} -> {}",
                        origin,
                        image.width(),
                        image.height(),
                        started.elapsed(),
                        target.display()
                    );
                }
                Err(error) => println!("{file} [{mime}] failed: {error}"),
            }
        }
    }
}

fn main() {
    #[cfg(unix)]
    unix::main();
}
