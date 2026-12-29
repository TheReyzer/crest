//! Local image conversion and ZIP creation for files kept on the Shelf.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use image::{ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder, imageops::FilterType};
use serde::Serialize;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const MAX_IMAGE_PIXELS: u64 = 64_000_000;
const MAX_IMAGE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ZIP_FILES: usize = 500;
const MAX_ZIP_DEPTH: usize = 32;
const MAX_ZIP_BYTES: u64 = 500 * 1024 * 1024;
const MAX_ZIP_NODES: usize = 2_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionOutput {
    path: String,
    size_before: u64,
    size_after: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageConvertFailure {
    path: String,
    error: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageConvertBatch {
    completed: Vec<ActionOutput>,
    failed: Vec<ImageConvertFailure>,
}

#[tauri::command]
pub async fn shelf_convert_image(
    paths: Vec<String>,
    format: String,
    quality: u8,
    max_edge: Option<u32>,
) -> Result<ImageConvertBatch, String> {
    tauri::async_runtime::spawn_blocking(move || convert_images(paths, &format, quality, max_edge))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn shelf_zip(paths: Vec<String>) -> Result<ActionOutput, String> {
    tauri::async_runtime::spawn_blocking(move || create_zip(paths))
        .await
        .map_err(|e| e.to_string())?
}

fn convert_images(
    paths: Vec<String>,
    format: &str,
    quality: u8,
    max_edge: Option<u32>,
) -> Result<ImageConvertBatch, String> {
    let output_format = match format {
        "jpeg" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        "webp" => ImageFormat::WebP,
        _ => return Err("Ungültiges Bildformat".into()),
    };
    if paths.is_empty() {
        return Err("Bitte wähle mindestens ein Bild aus".into());
    }
    let mut batch = ImageConvertBatch {
        completed: Vec::new(),
        failed: Vec::new(),
    };
    for path in paths {
        match convert_one(
            Path::new(&path),
            output_format,
            quality.clamp(1, 100),
            max_edge,
        ) {
            Ok(output) => batch.completed.push(output),
            Err(error) => batch.failed.push(ImageConvertFailure { path, error }),
        }
    }
    Ok(batch)
}

fn convert_one(
    source: &Path,
    output_format: ImageFormat,
    quality: u8,
    max_edge: Option<u32>,
) -> Result<ActionOutput, String> {
    let metadata = fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Die Quelle muss eine reguläre Datei sein".into());
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err("Bild zu groß".into());
    }
    let bytes = fs::read(source).map_err(|e| e.to_string())?;
    let input_format = image::guess_format(&bytes).map_err(|_| "Ungültiges Bild")?;
    let dimensions = ImageReader::with_format(Cursor::new(bytes.as_slice()), input_format)
        .into_dimensions()
        .map_err(|e| e.to_string())?;
    let (width, height) = dimensions;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err("Bild zu groß".into());
    }
    let shorter = width.min(height).max(1);
    if u64::from(width.max(height)) > u64::from(shorter) * 8 {
        return Err("Seitenverhältnis zu groß".into());
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(512 * 1024 * 1024);
    limits
        .reserve_buffer(width, height, image::ColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes.as_slice()), input_format);
    reader.limits(limits);
    let mut image = reader.decode().map_err(|e| e.to_string())?;
    if let Some(max_edge) = max_edge.filter(|edge| *edge > 0) {
        let largest = image.width().max(image.height());
        if largest > max_edge {
            image = image.resize(max_edge, max_edge, FilterType::Lanczos3);
        }
    }
    let mut encoded = Cursor::new(Vec::new());
    match output_format {
        ImageFormat::Jpeg => {
            let rgba = image.to_rgba8();
            let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
            for (x, y, pixel) in rgba.enumerate_pixels() {
                let alpha = u16::from(pixel[3]);
                let mut color = [0; 3];
                for channel in 0..3 {
                    color[channel] =
                        ((u16::from(pixel[channel]) * alpha + 255 * (255 - alpha)) / 255) as u8;
                }
                rgb.put_pixel(x, y, image::Rgb(color));
            }
            JpegEncoder::new_with_quality(&mut encoded, quality)
                .encode_image(&image::DynamicImage::ImageRgb8(rgb))
                .map_err(|e| e.to_string())?;
        }
        other => image
            .write_to(&mut encoded, other)
            .map_err(|e| e.to_string())?,
    }
    let extension = match output_format {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Png => "png",
        ImageFormat::WebP => "webp",
        _ => unreachable!(),
    };
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Image");
    let (output, mut file) =
        create_unique(source.with_file_name(format!("{stem}-converted.{extension}")))?;
    if let Err(error) = file.write_all(encoded.get_ref()) {
        let _ = fs::remove_file(&output);
        return Err(error.to_string());
    }
    Ok(ActionOutput {
        path: output.to_string_lossy().into_owned(),
        size_before: metadata.len(),
        size_after: encoded.get_ref().len() as u64,
    })
}

fn create_zip(paths: Vec<String>) -> Result<ActionOutput, String> {
    if paths.is_empty() {
        return Err("Bitte wähle mindestens eine Datei aus".into());
    }
    let inputs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let parent = inputs[0].parent().ok_or("Pasta de destino indisponível")?;
    let mut entries = Vec::new();
    let mut total = 0u64;
    let mut visited = 0usize;
    for input in &inputs {
        collect_files(
            input,
            input.file_name().unwrap_or_default(),
            0,
            &mut entries,
            &mut total,
            &mut visited,
        )?;
    }
    if entries.is_empty() {
        return Err("Die Auswahl enthält keine Dateien".into());
    }
    let (output, file) = create_unique(parent.join("Archive.zip"))?;
    let result = write_archive(file, &entries);
    if let Err(error) = result {
        let _ = fs::remove_file(&output);
        return Err(error);
    }
    let size_after = fs::metadata(&output).map_err(|e| e.to_string())?.len();
    Ok(ActionOutput {
        path: output.to_string_lossy().into_owned(),
        size_before: total,
        size_after,
    })
}

fn collect_files(
    path: &Path,
    prefix: &std::ffi::OsStr,
    depth: usize,
    entries: &mut Vec<(PathBuf, String)>,
    total: &mut u64,
    visited: &mut usize,
) -> Result<(), String> {
    if depth > MAX_ZIP_DEPTH {
        return Err("Der ausgewählte Ordner ist zu tief verschachtelt".into());
    }
    *visited += 1;
    if *visited > MAX_ZIP_NODES {
        return Err("Auswahl zu groß".into());
    }
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if metadata.file_type().is_symlink() {
        return Err("Verknüpfung nicht unterstützt".into());
    }
    if metadata.is_file() {
        if entries.len() >= MAX_ZIP_FILES || total.saturating_add(metadata.len()) > MAX_ZIP_BYTES {
            return Err("Auswahl zu groß".into());
        }
        let name = safe_zip_name(Path::new(prefix))?;
        entries.push((path.to_path_buf(), name));
        *total += metadata.len();
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err("Die Auswahl enthält ein nicht unterstütztes Element".into());
    }
    let mut children: Vec<_> = fs::read_dir(path)
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let relative = Path::new(prefix).join(child.file_name());
        collect_files(
            &child.path(),
            relative.as_os_str(),
            depth + 1,
            entries,
            total,
            visited,
        )?;
    }
    Ok(())
}

fn safe_zip_name(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().replace(['/', '\\'], "_")),
            _ => return Err("Ungültiger interner ZIP-Dateiname".into()),
        }
    }
    if parts.is_empty() {
        return Err("Leerer interner ZIP-Dateiname".into());
    }
    Ok(parts.join("/"))
}

fn write_archive(file: File, entries: &[(PathBuf, String)]) -> Result<(), String> {
    let mut archive = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut names = HashSet::new();
    let mut written = 0u64;
    for (path, original_name) in entries {
        let mut name = original_name.clone();
        if !names.insert(name.clone()) {
            let source = Path::new(original_name);
            let stem = source
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("File");
            let ext = source
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| format!(".{s}"))
                .unwrap_or_default();
            let parent = source
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| format!("{}/", p.to_string_lossy()))
                .unwrap_or_default();
            let mut number = 2;
            loop {
                name = format!("{parent}{stem} ({number}){ext}");
                if names.insert(name.clone()) {
                    break;
                }
                number += 1;
            }
        }
        archive
            .start_file(name, options)
            .map_err(|e| e.to_string())?;
        let mut input = File::open(path).map_err(|e| e.to_string())?;
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
            if count == 0 {
                break;
            }
            written = written.saturating_add(count as u64);
            if written > MAX_ZIP_BYTES {
                return Err("Auswahl zu groß".into());
            }
            archive
                .write_all(&buffer[..count])
                .map_err(|e| e.to_string())?;
        }
    }
    archive.finish().map(|_| ()).map_err(|e| e.to_string())
}

fn create_unique(base: PathBuf) -> Result<(PathBuf, File), String> {
    let parent = base.parent().ok_or("Zielordner nicht verfügbar")?;
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("File");
    let extension = base
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    for number in 1..=10_000 {
        let name = if number == 1 {
            format!("{stem}{extension}")
        } else {
            format!("{stem} ({number}){extension}")
        };
        let output = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
        {
            Ok(file) => return Ok((output, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("Es konnte kein freier Dateiname erstellt werden".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use std::sync::atomic::{AtomicU64, Ordering};
    use zip::ZipArchive;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "crest-shelf-actions-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn converts_rgba_png_to_jpeg_and_keeps_original() {
        let dir = temp_dir();
        let source = dir.join("photo.png");
        ImageBuffer::from_pixel(24, 12, Rgba([255u8, 0, 0, 0]))
            .save(&source)
            .unwrap();
        let before = fs::read(&source).unwrap();
        let result = convert_one(&source, ImageFormat::Jpeg, 82, Some(16)).unwrap();
        let converted = fs::read(&result.path).unwrap();
        assert_eq!(fs::read(&source).unwrap(), before);
        assert_eq!(image::guess_format(&converted).unwrap(), ImageFormat::Jpeg);
        let decoded = image::load_from_memory(&converted).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (16, 8));
        let pixel = decoded.to_rgb8().get_pixel(0, 0).0;
        assert!(pixel[0] > 240 && pixel[1] > 240 && pixel[2] > 240);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn converts_to_png_and_lossless_webp_without_upscaling() {
        let dir = temp_dir();
        let source = dir.join("photo.png");
        ImageBuffer::from_pixel(12, 8, Rgba([20u8, 40, 60, 255]))
            .save(&source)
            .unwrap();
        for format in [ImageFormat::Png, ImageFormat::WebP] {
            let result = convert_one(&source, format, 82, Some(1920)).unwrap();
            let bytes = fs::read(&result.path).unwrap();
            assert_eq!(image::guess_format(&bytes).unwrap(), format);
            let decoded = image::load_from_memory(&bytes).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (12, 8));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_extreme_aspect_ratio() {
        let dir = temp_dir();
        let source = dir.join("wide.png");
        ImageBuffer::from_pixel(90, 10, Rgba([20u8, 40, 60, 255]))
            .save(&source)
            .unwrap();
        assert!(convert_one(&source, ImageFormat::Jpeg, 82, None).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn zip_keeps_duplicate_names_distinct_and_reads_back() {
        let dir = temp_dir();
        let a = dir.join("a");
        let b = dir.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("same.txt"), b"one").unwrap();
        fs::write(b.join("same.txt"), b"two").unwrap();
        let result = create_zip(vec![
            a.join("same.txt").to_string_lossy().into_owned(),
            b.join("same.txt").to_string_lossy().into_owned(),
        ])
        .unwrap();
        let mut archive = ZipArchive::new(File::open(&result.path).unwrap()).unwrap();
        assert_eq!(archive.len(), 2);
        let first = archive.by_index(0).unwrap().name().to_string();
        let second = archive.by_index(1).unwrap().name().to_string();
        let mut names = vec![first, second];
        names.sort();
        assert_ne!(names[0], names[1]);
        let contents: Vec<Vec<u8>> = (0..2)
            .map(|index| {
                let mut file = archive.by_index(index).unwrap();
                let mut contents = Vec::new();
                file.read_to_end(&mut contents).unwrap();
                contents
            })
            .collect();
        assert!(contents.contains(&b"one".to_vec()));
        assert!(contents.contains(&b"two".to_vec()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_fake_image_and_symlink_input() {
        let dir = temp_dir();
        let fake = dir.join("fake.png");
        fs::write(&fake, b"not an image").unwrap();
        assert!(convert_one(&fake, ImageFormat::Png, 82, None).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = dir.join("link.txt");
            symlink(&fake, &link).unwrap();
            assert!(create_zip(vec![link.to_string_lossy().into_owned()]).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_successes_when_a_later_image_fails() {
        let dir = temp_dir();
        let source = dir.join("good.png");
        let invalid = dir.join("bad.png");
        ImageBuffer::from_pixel(12, 8, Rgba([20u8, 40, 60, 255]))
            .save(&source)
            .unwrap();
        fs::write(&invalid, b"not an image").unwrap();
        let batch = convert_images(
            vec![
                source.to_string_lossy().into_owned(),
                invalid.to_string_lossy().into_owned(),
            ],
            "png",
            82,
            None,
        )
        .unwrap();
        assert_eq!(batch.completed.len(), 1);
        assert_eq!(batch.failed.len(), 1);
        assert_eq!(batch.failed[0].path, invalid.to_string_lossy());
        assert!(Path::new(&batch.completed[0].path).exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
