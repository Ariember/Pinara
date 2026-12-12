//! User-selected local images painted without interactive elements.

use std::fs::{File, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, App, Bounds, Context, IntoElement as _, ObjectFit, ParentElement as _,
    PathPromptOptions, Pixels, RenderImage, Styled as _, Task, Window, canvas, div, point, px,
};
use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use pinara_core::settings::BackgroundFit;
use pinara_core::tr;
use pinara_engine::process::CancelToken;

use super::PinaraWorkbench;

const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DIMENSION: u32 = 8192;
const MAX_PIXELS: u64 = 16_000_000;
const LOAD_TIMEOUT: Duration = Duration::from_secs(8);

struct LoadedImage {
    image: Arc<RenderImage>,
    tile: Arc<RenderImage>,
}

struct LoadTask {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for LoadTask {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
pub(super) struct Background {
    path: Option<String>,
    loaded: Option<LoadedImage>,
    generation: u64,
    worker: Option<LoadTask>,
    picker: Option<Task<()>>,
    notice: Option<String>,
}

impl Background {
    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.worker = None;
        self.picker = None;
        self.notice = None;
    }
}

impl PinaraWorkbench {
    pub(crate) fn refresh_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.settings_ui.config.background_image.clone();
        if self.background.path == path {
            return;
        }
        self.background.cancel();
        self.background.path = path.clone();
        self.background.loaded = None;
        if let Some(path) = path {
            self.load_background(path, false, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn clear_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.background.cancel();
        self.background.path = None;
        self.background.loaded = None;
        self.update_app_settings(|settings| settings.background_image = None, window, cx);
        self.status_notice = tr!("settings.background.removed").into();
    }

    pub(crate) fn choose_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.background.picker.is_some() {
            return;
        }
        let generation = self.background.generation;
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("settings.background.choose").into()),
        });
        self.background.picker = Some(cx.spawn_in(window, async move |this, cx| {
            let result = prompt.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.background.generation != generation {
                    return;
                }
                this.background.picker = None;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            match path.to_str() {
                                Some(path) => {
                                    this.load_background(path.to_owned(), true, window, cx)
                                }
                                None => {
                                    this.background.notice =
                                        Some(tr!("settings.background.invalid_path").into())
                                }
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        this.background.notice =
                            Some(tr!("settings.background.picker_failed").into())
                    }
                }
                cx.notify();
            });
        }));
    }

    fn load_background(
        &mut self,
        path: String,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.background.cancel();
        self.background.notice = Some(tr!("settings.background.loading").into());
        let generation = self.background.generation;
        let expected_setting = self.settings_ui.config.background_image.clone();
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let worker_path = path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let decode_cancel = worker_cancel.clone();
            // shortcut: active decoding cancels at read/conversion checkpoints, use an interruptible decoder if immediate preemption is required.
            let mut job = tokio::task::spawn_blocking(move || {
                load_local_image(Path::new(&worker_path), &decode_cancel)
            });
            let result = tokio::select! {
                _ = worker_cancel.cancelled() => {
                    job.abort();
                    return;
                },
                result = tokio::time::timeout(LOAD_TIMEOUT, &mut job) => match result {
                    Ok(Ok(result)) => result,
                    Ok(Err(_)) => Err(tr!("settings.background.decode_failed").into()),
                    Err(_) => {
                        worker_cancel.cancel();
                        job.abort();
                        Err(tr!("settings.background.timeout").into())
                    }
                },
            };
            let _ = tx.send(result);
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.background.generation != generation
                    || this.settings_ui.config.background_image != expected_setting
                {
                    return;
                }
                this.background.worker = None;
                match result {
                    Ok(image) => {
                        this.background.loaded = Some(image);
                        this.background.path = Some(path.clone());
                        this.background.notice = None;
                        if save {
                            this.update_app_settings(
                                |settings| settings.background_image = Some(path),
                                window,
                                cx,
                            );
                            this.status_notice = tr!("settings.background.applied").into();
                        }
                    }
                    Err(error) => {
                        this.background.notice =
                            Some(tr!("settings.background.load_failed", reason = error));
                        this.status_notice = this.background.notice.clone().unwrap_or_default();
                    }
                }
                cx.notify();
            });
        });
        self.background.worker = Some(LoadTask {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    pub(crate) fn background_notice(&self) -> Option<&str> {
        self.background.notice.as_deref()
    }

    pub(crate) fn background_layer(&self, _cx: &App) -> Option<AnyElement> {
        let loaded = self.background.loaded.as_ref()?;
        let opacity = self.settings_ui.config.background_opacity.min(100);
        if opacity == 0 {
            return None;
        }
        let fit = self.settings_ui.config.background_fit;
        let image = if fit == BackgroundFit::Tile {
            &loaded.tile
        } else {
            &loaded.image
        }
        .clone();
        let artwork = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
                    return;
                }
                let mut paint = |image_bounds| {
                    if let Err(error) = window.paint_image(
                        bounds,
                        image_bounds,
                        Default::default(),
                        image.clone(),
                        0,
                        false,
                    ) {
                        tracing::warn!(%error, "background image paint failed");
                    }
                };
                if fit == BackgroundFit::Tile {
                    let tile = image.size(0).map(|value| px(u32::from(value) as f32));
                    let columns = (bounds.size.width / tile.width).ceil() as u32;
                    let rows = (bounds.size.height / tile.height).ceil() as u32;
                    for row in 0..rows {
                        for column in 0..columns {
                            paint(Bounds::new(
                                bounds.origin
                                    + point(tile.width * column as f32, tile.height * row as f32),
                                tile,
                            ));
                        }
                    }
                } else {
                    paint(fitted_bounds(fit, bounds, image.size(0)));
                }
            },
        )
        .size_full();
        // GPUI's Canvas paints its Style without applying element opacity.
        Some(
            div()
                .absolute()
                .inset_0()
                .size_full()
                .opacity(f32::from(opacity) / 100.)
                .child(artwork)
                .into_any_element(),
        )
    }
}

fn fitted_bounds(
    fit: BackgroundFit,
    bounds: Bounds<Pixels>,
    image: gpui_kit::Size<gpui_kit::DevicePixels>,
) -> Bounds<Pixels> {
    match fit {
        BackgroundFit::Cover => ObjectFit::Cover,
        BackgroundFit::Contain => ObjectFit::Contain,
        BackgroundFit::Stretch => ObjectFit::Fill,
        BackgroundFit::Tile => ObjectFit::None,
    }
    .get_bounds(bounds, image)
}

fn local_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(tr!("settings.background.invalid_path").into());
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return Err(tr!("settings.background.invalid_path").into());
        };
        let drive = match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return Err(tr!("settings.background.invalid_path").into()),
        };
        if path.components().any(
            |part| matches!(part, Component::Normal(name) if name.to_string_lossy().contains(':')),
        ) {
            return Err(tr!("settings.background.invalid_path").into());
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(root: *const u16) -> u32;
        }
        let root = [u16::from(drive), 58, 92, 0];
        // The terminated root buffer lives for the duration of this read-only Win32 call.
        if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6) {
            return Err(tr!("settings.background.invalid_path").into());
        }
    }
    Ok(())
}

fn open_local_file(
    path: &Path,
    guard: &CheckedReader<'_, ()>,
) -> Result<(File, Vec<File>), String> {
    local_path(path)?;
    let mut parents = Vec::new();
    let mut prefix = PathBuf::new();
    for component in path.components() {
        guard.check().map_err(|error| error.to_string())?;
        prefix.push(component);
        if !matches!(component, Component::Normal(_)) {
            continue;
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            const BACKUP_SEMANTICS: u32 = 0x0200_0000;
            const SHARE_READ_WRITE: u32 = 3;
            // Open the link itself, and hold ancestors against replacement while reading.
            options
                .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
                .share_mode(SHARE_READ_WRITE);
            if prefix != path {
                // Ancestors need only a stable handle, not directory-listing permission.
                options.access_mode(0);
            }
        }
        #[cfg(not(windows))]
        if std::fs::symlink_metadata(&prefix)
            .map_err(io_error)?
            .is_symlink()
        {
            return Err(tr!("settings.background.invalid_path").into());
        }
        let file = options.open(&prefix).map_err(io_error)?;
        let metadata = file.metadata().map_err(io_error)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            use std::os::windows::io::AsRawHandle as _;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetFileType(handle: *mut std::ffi::c_void) -> u32;
            }
            // File owns a valid handle throughout this call.
            if metadata.file_attributes() & 0x400 != 0
                || unsafe { GetFileType(file.as_raw_handle()) } != 1
            {
                return Err(tr!("settings.background.invalid_path").into());
            }
        }
        if prefix == path {
            if !metadata.is_file() {
                return Err(tr!("settings.background.invalid_path").into());
            }
            if metadata.len() > MAX_FILE_BYTES {
                return Err(tr!("settings.background.too_large").into());
            }
            return Ok((file, parents));
        }
        parents.push(file);
    }
    Err(tr!("settings.background.invalid_path").into())
}

fn io_error(error: io::Error) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => tr!("settings.background.permission_denied").into(),
        io::ErrorKind::NotFound => tr!("settings.background.not_found").into(),
        io::ErrorKind::TimedOut => tr!("settings.background.timeout").into(),
        _ => tr!("settings.background.read_failed").into(),
    }
}

struct CheckedReader<'a, R> {
    inner: R,
    cancel: &'a CancelToken,
    started: Instant,
}

impl<R> CheckedReader<'_, R> {
    fn check(&self) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other(tr!("settings.background.cancelled")));
        }
        if self.started.elapsed() >= LOAD_TIMEOUT {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                tr!("settings.background.timeout"),
            ));
        }
        Ok(())
    }
}

impl<R: Read> Read for CheckedReader<'_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.inner.read(output)
    }
}

impl<R: Seek> Seek for CheckedReader<'_, R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.check()?;
        self.inner.seek(position)
    }
}

fn load_local_image(path: &Path, cancel: &CancelToken) -> Result<LoadedImage, String> {
    let started = Instant::now();
    let guard = CheckedReader {
        inner: (),
        cancel,
        started,
    };
    guard.check().map_err(|error| error.to_string())?;
    let (file, parents) = open_local_file(path, &guard)?;
    let mut reader = CheckedReader {
        inner: file,
        cancel,
        started,
    }
    .take(MAX_FILE_BYTES + 1);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(io_error)?;
    drop((reader, parents));
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(tr!("settings.background.too_large").into());
    }
    decode_image(bytes, cancel, started)
}

fn decode_image(
    bytes: Vec<u8>,
    cancel: &CancelToken,
    started: Instant,
) -> Result<LoadedImage, String> {
    let format = image::guess_format(&bytes)
        .map_err(|_| tr!("settings.background.unsupported").to_string())?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Bmp
    ) {
        return Err(tr!("settings.background.unsupported").into());
    }
    let reader = CheckedReader {
        inner: Cursor::new(bytes),
        cancel,
        started,
    };
    let mut reader = ImageReader::with_format(io::BufReader::new(reader), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let failed = |_| tr!("settings.background.decode_failed").to_string();
    let mut decoder = reader.into_decoder().map_err(failed)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(tr!("settings.background.too_large").into());
    }
    let orientation = decoder.orientation().map_err(failed)?;
    let mut decoded = DynamicImage::from_decoder(decoder).map_err(failed)?;
    decoded.apply_orientation(orientation);
    let mut pixels = decoded.into_rgba8();
    let guard = CheckedReader {
        inner: (),
        cancel,
        started,
    };
    for (index, pixel) in pixels.pixels_mut().enumerate() {
        if index % 65_536 == 0 {
            guard.check().map_err(|error| error.to_string())?;
        }
        pixel.0.swap(0, 2);
    }
    let (width, height) = pixels.dimensions();
    let tile = if width < 256 || height < 256 {
        let mut tile = image::RgbaImage::new(
            width * 256u32.div_ceil(width),
            height * 256u32.div_ceil(height),
        );
        image::imageops::tile(&mut tile, &pixels);
        Some(Arc::new(RenderImage::new([image::Frame::new(tile)])))
    } else {
        None
    };
    let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
    guard.check().map_err(|error| error.to_string())?;
    Ok(LoadedImage {
        tile: tile.unwrap_or_else(|| image.clone()),
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, size};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "pinara-background-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn encoded(format: ImageFormat) -> Vec<u8> {
        let pixels = image::RgbImage::from_pixel(2, 3, image::Rgb([17, 83, 201]));
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(pixels)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn background_reads_local_unicode_image_and_repeats_small_tiles_without_changing_source() {
        let root = TestDirectory::new();
        let path = root.0.join("背景🙂.png");
        let bytes = encoded(ImageFormat::Png);
        std::fs::write(&path, &bytes).unwrap();
        let loaded = load_local_image(&path, &CancelToken::new()).unwrap();
        assert_eq!(loaded.image.size(0), size(2u32.into(), 3u32.into()));
        assert_eq!(&loaded.image.as_bytes(0).unwrap()[..4], &[201, 83, 17, 255]);
        assert_eq!(loaded.tile.size(0), size(256u32.into(), 258u32.into()));
        assert!(
            loaded
                .tile
                .as_bytes(0)
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [201, 83, 17, 255])
        );
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn background_decodes_supported_formats_and_rejects_truncated_or_other_content() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Bmp,
        ] {
            let bytes = encoded(format);
            let result = decode_image(bytes.clone(), &CancelToken::new(), Instant::now()).unwrap();
            assert_eq!(result.image.size(0), size(2u32.into(), 3u32.into()));
            assert!(
                decode_image(
                    bytes[..12.min(bytes.len())].to_vec(),
                    &CancelToken::new(),
                    Instant::now()
                )
                .is_err()
            );
        }
        for bytes in [
            b"<svg xmlns='http://www.w3.org/2000/svg'/>".as_slice(),
            b"GIF89a",
            b"not an image",
        ] {
            assert!(decode_image(bytes.to_vec(), &CancelToken::new(), Instant::now()).is_err());
        }
    }

    #[test]
    fn background_refuses_missing_files_directories_oversized_files_and_images() {
        let root = TestDirectory::new();
        let cancel = CancelToken::new();
        assert!(load_local_image(&root.0.join("missing.png"), &cancel).is_err());
        assert!(load_local_image(&root.0, &cancel).is_err());
        let path = root.0.join("large.png");
        File::create(&path)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(load_local_image(&path, &cancel).is_err());
        let pixels = image::RgbImage::new(MAX_DIMENSION + 1, 1);
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(pixels)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        assert!(decode_image(bytes.into_inner(), &cancel, Instant::now()).is_err());
    }

    #[test]
    fn background_cancellation_timeout_and_clear_invalidate_pending_work() {
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(decode_image(encoded(ImageFormat::Png), &cancel, Instant::now()).is_err());
        assert!(load_local_image(Path::new("invalid"), &cancel).is_err());
        let cancel = CancelToken::new();
        let mut reader = CheckedReader {
            inner: Cursor::new(vec![1]),
            cancel: &cancel,
            started: Instant::now() - LOAD_TIMEOUT,
        };
        assert_eq!(
            reader.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        let mut background = Background::default();
        let original = background.generation;
        background.cancel();
        assert_ne!(background.generation, original);
        assert!(background.worker.is_none());
    }

    #[test]
    fn background_layout_preserves_aspect_ratio_or_fills_as_requested() {
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(200.), px(100.)));
        let image = size(100u32.into(), 100u32.into());
        assert_eq!(
            fitted_bounds(BackgroundFit::Cover, bounds, image),
            Bounds::new(point(px(10.), px(-30.)), size(px(200.), px(200.)))
        );
        assert_eq!(
            fitted_bounds(BackgroundFit::Contain, bounds, image),
            Bounds::new(point(px(60.), px(20.)), size(px(100.), px(100.)))
        );
        assert_eq!(fitted_bounds(BackgroundFit::Stretch, bounds, image), bounds);
    }

    #[cfg(windows)]
    #[test]
    fn background_rejects_remote_device_relative_and_alternate_stream_paths_before_opening() {
        for path in [
            r"\\server\share\image.png",
            r"\\?\UNC\server\share\image.png",
            r"\\.\NUL",
            r"C:image.png",
            "https://example.com/image.png",
            r"C:\image.png:stream",
            r"C:\folder\..\image.png",
        ] {
            assert!(local_path(Path::new(path)).is_err(), "{path}");
        }
        let root = TestDirectory::new();
        let path = root.0.join("locked.png");
        std::fs::write(&path, encoded(ImageFormat::Png)).unwrap();
        use std::os::windows::fs::OpenOptionsExt as _;
        let _locked = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(load_local_image(&path, &CancelToken::new()).is_err());
    }

    #[gpui_kit::test]
    fn background_failed_selection_preserves_settings_and_clear_cancels_pending_results(
        cx: &mut TestAppContext,
    ) {
        use crate::app::tests::pump_until;
        use crate::workbench::WorkbenchConfig;
        use gpui_kit::test::TestWindowExt as _;
        use pinara_engine::EngineRuntime;

        cx.background_executor.allow_parking();
        let root = TestDirectory::new();
        let config_dir = root.0.join("config");
        std::fs::create_dir(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("settings.toml"),
            "show_bottom_panel_on_startup = false\n",
        )
        .unwrap();
        let source = root.0.join("main.c");
        std::fs::write(&source, "// 保留🙂\nint main(void) {}\n").unwrap();
        let path = root.0.join("背景.png");
        std::fs::write(&path, encoded(ImageFormat::Png)).unwrap();
        let selected = path.to_string_lossy().into_owned();
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(root.0.clone()),
                Some(source.clone()),
                WorkbenchConfig {
                    config_dir: Some(config_dir),
                    auto_probe_tools_on_startup: false,
                    ..WorkbenchConfig::default()
                },
                window,
                cx,
            )
        });
        pump_until(vcx, 600, |cx| {
            wb.read_with(cx, |wb, _| {
                wb.settings_ui.config_loaded && wb.active_tab().is_some()
            })
        });
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| wb.choose_background(window, cx));
        });
        assert!(vcx.did_prompt_for_paths());
        vcx.simulate_path_prompt_response(|options| {
            assert!(options.files);
            assert!(!options.directories && !options.multiple);
            None
        });
        vcx.run_until_parked();
        wb.read_with(vcx, |wb, _| {
            assert!(wb.settings_ui.config.background_image.is_none());
            assert!(wb.background.loaded.is_none());
        });
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| wb.choose_background(window, cx));
        });
        vcx.simulate_path_prompt_response(|_| Some(vec![path.clone()]));
        pump_until(vcx, 600, |cx| {
            wb.read_with(cx, |wb, _| wb.background.worker.is_none())
        });
        let image_id = wb.read_with(vcx, |wb, cx| {
            assert_eq!(
                wb.settings_ui.config.background_image.as_deref(),
                Some(selected.as_str())
            );
            assert!(wb.background.notice.is_none());
            assert!(wb.background_layer(cx).is_some());
            wb.background.loaded.as_ref().unwrap().image.id
        });
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| {
                wb.load_background(
                    root.0.join("missing.png").to_string_lossy().into_owned(),
                    true,
                    window,
                    cx,
                )
            });
        });
        pump_until(vcx, 600, |cx| {
            wb.read_with(cx, |wb, _| wb.background.worker.is_none())
        });
        wb.read_with(vcx, |wb, _| {
            assert_eq!(
                wb.settings_ui.config.background_image.as_deref(),
                Some(selected.as_str())
            );
            assert_eq!(wb.background.loaded.as_ref().unwrap().image.id, image_id);
            assert!(wb.background.notice.is_some());
        });
        VisualTestContext::update(vcx, |window, cx| {
            wb.update(cx, |wb, cx| {
                for fit in [
                    BackgroundFit::Cover,
                    BackgroundFit::Contain,
                    BackgroundFit::Stretch,
                    BackgroundFit::Tile,
                ] {
                    wb.settings_ui.config.background_fit = fit;
                    assert!(wb.background_layer(cx).is_some());
                }
                wb.settings_ui.config.background_opacity = 0;
                assert!(wb.background_layer(cx).is_none());
                wb.settings_ui.config.background_opacity = 12;
                wb.active_tab_mut()
                    .unwrap()
                    .editor
                    .set_manual_readonly(true, cx);
            });
            window.render_frame(cx);
            wb.update(cx, |wb, cx| {
                wb.load_background(selected.clone(), true, window, cx);
                let cancel = wb.background.worker.as_ref().unwrap().cancel.clone();
                wb.clear_background(window, cx);
                assert!(cancel.is_cancelled());
                assert!(wb.background.loaded.is_none());
                assert!(wb.settings_ui.config.background_image.is_none());
                wb.load_background(selected.clone(), true, window, cx);
            });
        });
        pump_until(vcx, 600, |cx| {
            wb.read_with(cx, |wb, _| wb.background.worker.is_none())
        });
        wb.read_with(vcx, |wb, cx| {
            assert_eq!(
                wb.settings_ui.config.background_image.as_deref(),
                Some(selected.as_str())
            );
            assert!(wb.background.loaded.is_some());
            let editor = &wb.active_tab().unwrap().editor;
            assert!(editor.is_manual_readonly());
            assert_eq!(editor.snapshot_text(cx), "// 保留🙂\nint main(void) {}\n");
            assert!(!wb.active_tab().unwrap().meta.is_dirty());
        });
        assert_eq!(
            std::fs::read_to_string(source).unwrap(),
            "// 保留🙂\nint main(void) {}\n"
        );
    }
}
