//! 800x600 logical RGBA canvas, archive image blitting and CoreKit/roukaku-text
//! glyph compositing. Native builds can record the same draws as a GPU scene.
#[cfg(not(target_arch = "wasm32"))]
mod gpu;
use roukaku_core::Hash256;
use roukaku_media_core::GlyphBitmapFormat;
use roukaku_text::{
    CosmicTextLayoutProvider, FontBindingContext, LayoutConstraint, OverflowPolicy, PackagedFont,
    TextDirection, TextLayoutConfig, TextLayoutRequest, TextRun, WrapPolicy,
};
use shinki_emu_sdk::TextScene;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

pub const WIDTH: u32 = 800;
pub const HEIGHT: u32 = 600;
const FONT_FAMILY: &str = "Noto Sans SC";
const FONT_BYTES: &[u8] = include_bytes!("../Resources/NotoSansSC-Variable.ttf");

pub type RgbaImage = image::RgbaImage;

fn make_text_scene() -> Option<TextScene> {
    let font = PackagedFont {
        asset_id: "asset:/font/flyingshine/noto-sans-sc".into(),
        family: FONT_FAMILY.into(),
        face_index: 0,
        hash: Hash256::from_sha256(FONT_BYTES),
        license_id: "OFL-1.1".into(),
        subset: None,
        coverage: roukaku_text::font_unicode_coverage(FONT_BYTES, 0).ok()?,
        targets: vec!["shinki-emu-flyingshine-dsf".into()],
        profiles: vec!["flyingshine-dsf".into()],
        bytes: FONT_BYTES.to_vec(),
    };
    let provider = CosmicTextLayoutProvider::new(
        FontBindingContext {
            target: "shinki-emu-flyingshine-dsf".into(),
            profile: "flyingshine-dsf".into(),
            default_locale: "zh-Hans".into(),
        },
        vec![font],
        TextLayoutConfig::production_defaults(),
    )
    .ok()?;
    Some(TextScene::new(provider))
}

static TEXT_SCENE: LazyLock<Option<Mutex<TextScene>>> =
    LazyLock::new(|| make_text_scene().map(Mutex::new));

fn text_scene() -> Option<&'static Mutex<TextScene>> {
    TEXT_SCENE.as_ref()
}

pub struct Canvas {
    pub pixels: Arc<Vec<u8>>,
    spare: Option<Arc<Vec<u8>>>,
    #[cfg(not(target_arch = "wasm32"))]
    scene: Option<gpu::Presentation>,
}

impl Canvas {
    pub fn new() -> Self {
        let mut pixels = vec![0u8; (WIDTH * HEIGHT) as usize * 4];
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Self {
            pixels: Arc::new(pixels),
            spare: None,
            #[cfg(not(target_arch = "wasm32"))]
            scene: None,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn open(
        host: Option<shinki_emu_sdk::gpu_scene::GpuSceneHost>,
        requested: shinki_emu_abi::Extent,
    ) -> Result<Self, String> {
        Ok(match gpu::Presentation::open(host, requested)? {
            Some(scene) => Self {
                pixels: Arc::default(),
                spare: None,
                scene: Some(scene),
            },
            None => Self::new(),
        })
    }

    pub fn raster(&self) -> shinki_emu_abi::Extent {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &self.scene {
            return scene.raster();
        }
        crate::LOGICAL
    }

    pub fn present(&mut self) -> Result<Option<Arc<Vec<u8>>>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            return scene.submit().map(|frame| frame.map(Arc::new));
        }
        Ok(Some(self.pixels.clone()))
    }

    // Only recycle a CPU frame after its last host lease ends.
    pub fn recycle(&mut self, mut old: Arc<Vec<u8>>) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.scene.is_some() {
            return;
        }
        if Arc::get_mut(&mut old).is_some() {
            self.spare = Some(old);
        }
    }

    pub fn movie(&mut self, frame: RgbaImage) {
        self.fill(0, 0, 0);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            let (w, h) = frame.dimensions();
            scene.transient(frame.into_raw(), w, h, 1.0);
            return;
        }
        self.blit_fit(&Arc::new(frame), 0, 0, WIDTH as i32, HEIGHT as i32, 1.0);
    }

    pub fn flash(&mut self, frame: &[u8]) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            scene.transient(frame.to_vec(), WIDTH, HEIGHT, 0.5);
            return;
        }
        for (dst, src) in Arc::make_mut(&mut self.pixels).chunks_exact_mut(4).zip(frame.chunks_exact(4)) {
            for c in 0..3 {
                dst[c] = ((u16::from(dst[c]) + u16::from(src[c])) / 2) as u8;
            }
        }
    }

    pub fn fill(&mut self, r: u8, g: u8, b: u8) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            scene.clear([r, g, b, 255]);
            return;
        }
        // A full clear overwrites every pixel. Never clone the previous image.
        if Arc::get_mut(&mut self.pixels).is_none() {
            self.pixels = self.spare.take().unwrap_or_else(|| {
                Arc::new(vec![0; (WIDTH * HEIGHT * 4) as usize])
            });
        }
        for px in Arc::make_mut(&mut self.pixels).chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4]) {
        let x0 = x.max(0) as u32;
        let y0 = y.max(0) as u32;
        let x1 = (x + w).clamp(0, WIDTH as i32) as u32;
        let y1 = (y + h).clamp(0, HEIGHT as i32) as u32;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            scene.rect(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0), rgba);
            return;
        }
        let pixels = Arc::make_mut(&mut self.pixels);
        for py in y0..y1 {
            for px in x0..x1 {
                let i = ((py * WIDTH + px) * 4) as usize;
                blend(&mut pixels[i..i + 4], rgba);
            }
        }
    }

    pub fn blit(&mut self, image: &Arc<RgbaImage>, x: i32, y: i32, opacity: f32) {
        if opacity <= 0.0 {
            return;
        }
        let opacity = opacity.min(1.0);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            scene.image(
                image,
                roukaku_media_core::RectI::new(x, y, image.width(), image.height()),
                opacity,
            );
            return;
        }
        let (iw, ih) = (image.width() as i32, image.height() as i32);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + iw).min(WIDTH as i32);
        let y1 = (y + ih).min(HEIGHT as i32);
        let pixels = Arc::make_mut(&mut self.pixels);
        for py in y0..y1 {
            for px in x0..x1 {
                let src = (((py - y) as u32 * iw as u32 + (px - x) as u32) * 4) as usize;
                let sp = &image.as_raw()[src..src + 4];
                if sp[3] == 0 {
                    continue;
                }
                let a = (sp[3] as f32 * opacity) as u8;
                let dst = ((py as u32 * WIDTH + px as u32) * 4) as usize;
                blend(&mut pixels[dst..dst + 4], [sp[0], sp[1], sp[2], a]);
            }
        }
    }

    pub fn blit_fit(
        &mut self,
        image: &Arc<RgbaImage>,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        opacity: f32,
    ) {
        if opacity <= 0.0 || w <= 0 || h <= 0 {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            scene.image(
                image,
                roukaku_media_core::RectI::new(x, y, w as u32, h as u32),
                opacity.min(1.0),
            );
            return;
        }
        let src_w = image.width() as f32;
        let src_h = image.height() as f32;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(WIDTH as i32);
        let y1 = (y + h).min(HEIGHT as i32);
        let pixels = Arc::make_mut(&mut self.pixels);
        for py in y0..y1 {
            let sy = (((py - y) as f32 + 0.5) * src_h / h as f32).floor() as u32;
            let sy = sy.min(image.height() - 1);
            for px in x0..x1 {
                let sx = (((px - x) as f32 + 0.5) * src_w / w as f32).floor() as u32;
                let sx = sx.min(image.width() - 1);
                let src = ((sy * image.width() + sx) * 4) as usize;
                let sp = &image.as_raw()[src..src + 4];
                if sp[3] == 0 {
                    continue;
                }
                let a = (sp[3] as f32 * opacity) as u8;
                let dst = ((py as u32 * WIDTH + px as u32) * 4) as usize;
                blend(&mut pixels[dst..dst + 4], [sp[0], sp[1], sp[2], a]);
            }
        }
    }

    pub fn darken(&mut self, alpha: f32) {
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            scene.rect(0, 0, WIDTH, HEIGHT, [0, 0, 0, (a * 255.0).round() as u8]);
            return;
        }
        for px in Arc::make_mut(&mut self.pixels).chunks_exact_mut(4) {
            px[0] = (px[0] as f32 * (1.0 - a)) as u8;
            px[1] = (px[1] as f32 * (1.0 - a)) as u8;
            px[2] = (px[2] as f32 * (1.0 - a)) as u8;
        }
    }

    /// Composite text with a 2px dark drop shadow, matching the original
    /// full-screen white lettering.
    pub fn draw_text(
        &mut self,
        text: &str,
        x: i32,
        y: i32,
        max_width: f32,
        font_size: f32,
        line_height: f32,
        color: [u8; 4],
        shadow: bool,
    ) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, line_height);
        }
        let request = text_request(text, x, y, max_width, font_size, line_height);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(scene) = &mut self.scene {
            return scene.text(request, x, y, color, shadow);
        }
        let Some(scene) = text_scene() else {
            return (0.0, 0.0);
        };
        let layout = {
            let guard = scene.lock().unwrap_or_else(|e| e.into_inner());
            guard.layout_shared(&request).ok()
        };
        let Some(layout) = layout else {
            return (0.0, 0.0);
        };
        let mut resources: HashMap<&str, &roukaku_text::GlyphResource> = HashMap::new();
        for res in &layout.glyph_resources {
            resources.insert(res.resource_id.as_str(), res);
        }
        let shadow_color = [0u8, 0, 0, 255];
        let passes: &[([u8; 4], i32, i32)] = if shadow {
            &[(shadow_color, 2, 2), (color, 0, 0)]
        } else {
            &[(color, 0, 0)]
        };
        let pixels = Arc::make_mut(&mut self.pixels);
        for (pass_color, ox, oy) in passes {
            for run in &layout.shaped_runs {
                for glyph in &run.glyphs {
                    let Some(id) = glyph.resource_id.as_deref() else {
                        continue;
                    };
                    let Some(res) = resources.get(id) else {
                        continue;
                    };
                    let (Some(rx), Some(ry)) = (glyph.render_x, glyph.render_y) else {
                        continue;
                    };
                    let bmp = &res.bitmap;
                    let (bw, bh) = (bmp.width as i32, bmp.height as i32);
                    let bytes = bmp.pixels.as_slice();
                    if bmp.format == GlyphBitmapFormat::Alpha8 {
                        let px0 = x + rx + ox;
                        let py0 = y + ry + oy;
                        for by in 0..bh {
                            let dy = py0 + by;
                            if !(0..HEIGHT as i32).contains(&dy) {
                                continue;
                            }
                            for bx in 0..bw {
                                let dx = px0 + bx;
                                if !(0..WIDTH as i32).contains(&dx) {
                                    continue;
                                }
                                let a = bytes[(by as u32 * bmp.width + bx as u32) as usize];
                                if a == 0 {
                                    continue;
                                }
                                let alpha = (u16::from(a) * u16::from(pass_color[3]) / 255) as u8;
                                let di = ((dy as u32 * WIDTH + dx as u32) * 4) as usize;
                                blend(
                                    &mut pixels[di..di + 4],
                                    [pass_color[0], pass_color[1], pass_color[2], alpha],
                                );
                            }
                        }
                    }
                }
            }
        }
        (layout.width, layout.height)
    }
}

fn text_request(
    text: &str,
    x: i32,
    y: i32,
    max_width: f32,
    font_size: f32,
    line_height: f32,
) -> TextLayoutRequest {
    TextLayoutRequest {
        key: format!(
            "fs:{}:{x}:{y}:{max_width}:{font_size}:{line_height}:{}",
            text.len(),
            fnv1a(text.as_bytes())
        ),
        runs: vec![TextRun {
            text: text.to_owned(),
            language: "zh-Hans".into(),
            script: Some("Hani".into()),
            direction: TextDirection::LeftToRight,
            ruby: Vec::new(),
            voice: None,
        }],
        constraint: LayoutConstraint {
            rendering_preset: Default::default(),
            raster_scale: 1.0,
            max_width,
            max_height: None,
            max_lines: None,
            font_size,
            line_height,
            wrap: WrapPolicy::Glyph,
            overflow: OverflowPolicy::Visible,
        },
        font_families: vec![FONT_FAMILY.into()],
        features: Vec::new(),
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn blend(dst: &mut [u8], src: [u8; 4]) {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    if sa == 255 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = 255;
        return;
    }
    let da = u32::from(dst[3]);
    let out_a = sa + da * (255 - sa) / 255;
    if out_a == 0 {
        return;
    }
    for c in 0..3 {
        let s = u32::from(src[c]) * sa;
        let d = u32::from(dst[c]) * da * (255 - sa) / 255;
        dst[c] = ((s + d) / out_a) as u8;
    }
    dst[3] = out_a as u8;
}

#[test]
fn cpu_publication_shares_until_modified_and_reuses_unleased_frames() {
    let mut canvas = Canvas::new();
    canvas.fill(10, 20, 30);
    let first = canvas.present().unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &canvas.pixels));
    let retained = first.clone();
    canvas.fill_rect(0, 0, 1, 1, [255, 0, 0, 255]);
    assert_eq!(&retained[..4], &[10, 20, 30, 255]);
    assert_eq!(&canvas.pixels[4..8], &[10, 20, 30, 255]);
    assert_ne!(&canvas.pixels[..4], &retained[..4]);
    canvas.recycle(first);
    assert!(canvas.spare.is_none());
    let second = canvas.present().unwrap().unwrap();
    canvas.fill(7, 8, 9);
    let third = canvas.present().unwrap().unwrap();
    let spare_ptr = second.as_ptr();
    canvas.recycle(second);
    canvas.fill(3, 4, 5);
    assert_eq!(canvas.pixels.as_ptr(), spare_ptr);
    assert_eq!(&retained[..4], &[10, 20, 30, 255]);
    assert_eq!(&third[..4], &[7, 8, 9, 255]);
    assert!(canvas.pixels.chunks_exact(4).all(|px| px == [3, 4, 5, 255]));
}
