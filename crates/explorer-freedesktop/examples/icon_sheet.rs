//! Renders a contact sheet of resolved icons for visual checks:
//! `cargo run -p explorer-freedesktop --example icon_sheet -- out.png [size] [dark]`.

#[cfg(unix)]
mod unix {
    use std::path::Path;

    use explorer_freedesktop::icon_theme::Appearance;
    use explorer_freedesktop::icons;

    const NAMES: [&str; 16] = [
        "notes.txt",
        "photo.png",
        "song.mp3",
        "movie.mkv",
        "archive.tar.gz",
        "doc.pdf",
        "sheet.ods",
        "main.rs",
        "index.html",
        "script.sh",
        "data.json",
        "font.ttf",
        "disk.iso",
        "deb.deb",
        "slides.pptx",
        "unknown.zzzz",
    ];

    pub fn main() {
        let mut args = std::env::args().skip(1);
        let output = args.next().unwrap_or_else(|| "icon_sheet.png".to_owned());
        let size: u32 = args
            .next()
            .and_then(|value| value.parse().ok())
            .unwrap_or(48);
        let appearance = if args.next().as_deref() == Some("dark") {
            Appearance::Dark
        } else {
            Appearance::Light
        };
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
        let mut resolved = vec![
            icons::icon_for_path(Path::new("/"), size, 1, appearance),
            icons::icon_for_path(Path::new(&home), size, 1, appearance),
            icons::icon_for_path(Path::new("/tmp"), size, 1, appearance),
            icons::icon_for_path(Path::new("/bin/ls"), size, 1, appearance),
        ];
        resolved.extend(
            NAMES
                .iter()
                .map(|name| icons::icon_for_name(name, false, size, 1, appearance)),
        );
        let columns = 10;
        let rows = resolved.len().div_ceil(columns);
        let cell = size + 8;
        let mut sheet = image::RgbaImage::from_pixel(
            cell * u32::try_from(columns).unwrap(),
            cell * u32::try_from(rows).unwrap(),
            if appearance == Appearance::Dark {
                image::Rgba([32, 32, 32, 255])
            } else {
                image::Rgba([250, 250, 250, 255])
            },
        );
        for (index, icon) in resolved.iter().enumerate() {
            let Some(icon) = icon else { continue };
            println!("{index:2} {}", icon.source.display());
            let x0 = u32::try_from(index % columns).unwrap() * cell + 4;
            let y0 = u32::try_from(index / columns).unwrap() * cell + 4;
            for (offset, pixel) in icon.bitmap.rgba.as_chunks::<4>().0.iter().enumerate() {
                let offset = u32::try_from(offset).unwrap();
                let target = sheet.get_pixel_mut(x0 + offset % size, y0 + offset / size);
                let alpha = u32::from(pixel[3]);
                for channel in 0..3 {
                    let blended = u32::from(pixel[channel])
                        + u32::from(target[channel]) * (255 - alpha) / 255;
                    target[channel] = u8::try_from(blended.min(255)).unwrap();
                }
            }
        }
        sheet.save(&output).expect("save sheet");
    }
}

fn main() {
    #[cfg(unix)]
    unix::main();
}
