//! Prints the detected type, default application, and "Open with" candidates for files:
//! `cargo run -p explorer-freedesktop --example open_with -- FILE...`.

#[cfg(unix)]
mod unix {
    use std::path::Path;

    use explorer_freedesktop::desktop_entry::scan_applications;
    use explorer_freedesktop::mime::MimeDatabase;
    use explorer_freedesktop::mimeapps::Associations;

    pub fn main() {
        let database = MimeDatabase::global();
        let apps = scan_applications();
        let associations = Associations::load();
        for argument in std::env::args().skip(1) {
            let (mime, source) = database.type_for_path(Path::new(&argument));
            let chain = database.ancestry(&mime);
            println!("{argument}: {mime} ({source:?}) chain={chain:?}");
            if let Some(default) = associations.default_app(&chain, &apps) {
                println!("  default: {} ({})", default.name, default.id);
            }
            for candidate in associations.candidates(&chain, &apps) {
                println!("  - {} ({})", candidate.name, candidate.id);
            }
        }
    }
}

fn main() {
    #[cfg(unix)]
    unix::main();
}
