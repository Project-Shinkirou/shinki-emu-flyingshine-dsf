//! Native presentation for DSF. The VM always draws in 800 × 600 coordinates.
//! The VM thread owns the GPU target, resident image owners and glyph atlas.
use super::{HEIGHT, RgbaImage, WIDTH};
use roukaku_byte_source::OwnedByteBuffer;
use roukaku_media_core::{
    BlendMode, Extent2D, OwnedPixelBuffer, RectI, SceneCommand, TextureFrame, Transform2D,
};
use roukaku_platform::SceneFrame;
use shinki_emu_abi::Extent;
use shinki_emu_sdk::{
    SceneTextureResidency, StageCanvas, TextScene, TextSceneLayout,
    gpu_scene::{GpuSceneHost, SceneOutput, SceneRequirements, register_scaled_assets},
    native_wgpu_instance,
};
use std::sync::Arc;

pub(super) struct Presentation {
    output: SceneOutput,
    mapping: StageCanvas,
    residency: SceneTextureResidency,
    text: TextScene,
    sequence: u64,
    layers: Layers,
}

#[derive(Default)]
struct Layers {
    draws: Vec<SceneCommand>,
    // The position is the number of non-text commands preceding a text pass.
    text: Vec<TextSceneLayout>,
    positions: Vec<usize>,
    transient: Vec<usize>,
}

impl Layers {
    fn texture(&mut self, frame: TextureFrame, destination: RectI, opacity: f32, transient: bool) {
        if transient {
            self.transient.push(frame.rgba8.as_ref().as_ptr() as usize);
        }
        self.draws.push(SceneCommand::Texture {
            id: format!("dsf-image-{}", self.draws.len()),
            frame,
            destination,
            opacity,
            blend: BlendMode::Alpha,
        });
    }

    fn eligible(&self, frame: &TextureFrame) -> bool {
        !self
            .transient
            .contains(&(frame.rgba8.as_ref().as_ptr() as usize))
    }

    fn text(&mut self, mut region: TextSceneLayout) {
        // Same-string labels and their shadows must have independent draw keys.
        region.request.key = format!("dsf-text-{}", self.text.len());
        self.positions.push(self.draws.len());
        self.text.push(region);
    }

    fn scene_commands(
        &self,
        mapping: StageCanvas,
        residency: &mut SceneTextureResidency,
        text: &mut TextScene,
    ) -> Result<Vec<SceneCommand>, String> {
        let density = mapping.scale();
        let parts = text
            .frame_parts(&self.text, density)
            .map_err(|e| e.to_string())?;
        let mut commands = parts.lifecycle;
        commands.push(SceneCommand::PushClip {
            rect: mapping.viewport_rect().map_err(|e| e.to_string())?,
        });
        commands.push(SceneCommand::PushTransform {
            transform: mapping.logical_to_raster_transform(),
        });
        let mut next = 0;
        let mut layouts = parts.layouts.into_iter();
        for ((&at, region), index) in self.positions.iter().zip(&self.text).zip(0..) {
            commands.extend_from_slice(&self.draws[next..at]);
            next = at;
            // TextScene batches are already rasterized in physical pixels.
            commands.push(SceneCommand::PushTransform {
                transform: Transform2D {
                    m11: density.recip(),
                    m22: density.recip(),
                    ..Transform2D::IDENTITY
                },
            });
            let layout = layouts
                .next()
                .ok_or_else(|| format!("missing DSF text batch {index}"))?;
            debug_assert_eq!(layout.layout_id, region.request.key);
            commands.extend(layout.commands);
            commands.push(SceneCommand::PopTransform);
        }
        commands.extend_from_slice(&self.draws[next..]);
        commands.extend([SceneCommand::PopTransform, SceneCommand::PopClip]);
        let sources = commands
            .iter()
            .map(|command| match command {
                SceneCommand::Texture { frame, .. } => {
                    Some(RectI::new(0, 0, frame.width, frame.height))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        residency
            .prepare_with_sources(&mut commands, &sources)
            .map_err(|e| e.to_string())?;
        Ok(commands)
    }
}

impl Presentation {
    pub(super) fn open(
        host: Option<GpuSceneHost>,
        requested: Extent,
    ) -> Result<Option<Self>, String> {
        let output = match SceneOutput::try_hosted(host, SceneRequirements::Sprites)
            .map_err(|e| e.to_string())?
        {
            Some(output) => output,
            None if requested == Extent::default() || requested == crate::LOGICAL => {
                return Ok(None);
            }
            // Headless hosts can request a native raster without a shared GPU target.
            // A missing graphics adapter still leaves the original software canvas usable.
            None => {
                let Ok(instance) = native_wgpu_instance() else {
                    return Ok(None);
                };
                let Ok(output) = SceneOutput::offscreen(instance) else {
                    return Ok(None);
                };
                output
            }
        };
        let raster = if requested == Extent::default() {
            crate::LOGICAL
        } else {
            requested
        };
        output.validate_raster(raster).map_err(|e| e.to_string())?;
        let mapping = StageCanvas::new(
            Extent2D::new(WIDTH, HEIGHT),
            Extent2D::new(raster.width, raster.height),
        )
        .map_err(|e| e.to_string())?;
        Ok(Some(Self {
            output,
            mapping,
            residency: SceneTextureResidency::default(),
            text: super::make_text_scene().ok_or("unable to initialize DSF font")?,
            sequence: 0,
            layers: Layers::default(),
        }))
    }

    pub(super) fn raster(&self) -> Extent {
        let size = self.mapping.raster();
        Extent {
            width: size.width,
            height: size.height,
        }
    }

    pub(super) fn clear(&mut self, rgba: [u8; 4]) {
        self.layers.draws.clear();
        self.layers.positions.clear();
        self.layers.text.clear();
        self.layers.transient.clear();
        self.rect(0, 0, WIDTH, HEIGHT, rgba);
    }

    pub(super) fn rect(&mut self, x: u32, y: u32, width: u32, height: u32, rgba: [u8; 4]) {
        if width > 0 && height > 0 && rgba[3] != 0 {
            self.layers.draws.push(SceneCommand::Rect {
                id: format!("dsf-rect-{}", self.layers.draws.len()),
                x,
                y,
                width,
                height,
                rgba,
            });
        }
    }

    pub(super) fn image(&mut self, image: &Arc<RgbaImage>, destination: RectI, opacity: f32) {
        let frame = TextureFrame {
            width: image.width(),
            height: image.height(),
            rgba8: OwnedPixelBuffer::from_owned(OwnedByteBuffer::from_owner(
                Arc::clone(image),
                |image| image.as_raw().as_slice(),
            )),
        };
        self.layers.texture(frame, destination, opacity, false);
    }

    pub(super) fn transient(&mut self, pixels: Vec<u8>, width: u32, height: u32, opacity: f32) {
        self.layers.texture(
            TextureFrame {
                width,
                height,
                rgba8: pixels.into(),
            },
            RectI::new(0, 0, WIDTH, HEIGHT),
            opacity,
            true,
        );
    }

    pub(super) fn text(
        &mut self,
        request: roukaku_text::TextLayoutRequest,
        x: i32,
        y: i32,
        color: [u8; 4],
        shadow: bool,
    ) -> (f32, f32) {
        let Ok(layout) = self.text.layout_shared(&request) else {
            return (0.0, 0.0);
        };
        if shadow {
            self.layers.text(TextSceneLayout {
                request: request.clone(),
                translation: (x + 2, y + 2),
                rgba: [0, 0, 0, 255],
                outline: None,
            });
        }
        self.layers.text(TextSceneLayout {
            request,
            translation: (x, y),
            rgba: color,
            outline: None,
        });
        (layout.width, layout.height)
    }

    pub(super) fn submit(&mut self) -> Result<Option<Vec<u8>>, String> {
        let mut commands =
            self.layers
                .scene_commands(self.mapping, &mut self.residency, &mut self.text)?;
        if self.mapping.logical() != self.mapping.raster() && self.output.supports_asset_filter() {
            register_scaled_assets(
                self.mapping,
                &mut commands,
                |frame| self.layers.eligible(frame),
                |id, source, pixels, target, flags| {
                    self.output
                        .register_filtered_asset(id, source, pixels, target, flags)
                },
            )
            .map_err(|e| e.to_string())?;
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or("DSF scene sequence overflow")?;
        let raster = self.raster();
        self.output
            .submit(
                &SceneFrame {
                    sequence: self.sequence,
                    width: raster.width,
                    height: raster.height,
                    clear_rgba: [0, 0, 0, 255],
                    commands,
                    semantics: None,
                },
                crate::LOGICAL,
            )
            .map(|pixels| pixels.map(|p| p.as_ref().to_vec()))
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shinki_emu_abi::GPU_ASSET_FILTER_ALPHA_SAFE;

    #[test]
    fn archive_sprites_register_once_and_keep_original_geometry() {
        let mapping =
            StageCanvas::new(Extent2D::new(WIDTH, HEIGHT), Extent2D::new(3840, 2160)).unwrap();
        let mut residency = SceneTextureResidency::default();
        let mut text = super::super::make_text_scene().unwrap();
        let mut layers = Layers::default();
        let destination = RectI::new(15, 25, 16, 16);
        let frame = TextureFrame {
            width: 16,
            height: 16,
            rgba8: vec![112; 16 * 16 * 4].into(),
        };
        layers.texture(frame.clone(), destination, 0.5, false);
        layers.texture(frame, destination, 0.75, false);
        let mut commands = layers
            .scene_commands(mapping, &mut residency, &mut text)
            .unwrap();
        let mut registered = Vec::new();
        register_scaled_assets::<()>(
            mapping,
            &mut commands,
            |frame| layers.eligible(frame),
            |id, src, _, target, flags| {
                assert_eq!(src.width, 16);
                assert_eq!(target.width, 58);
                assert_eq!(target.height, 58);
                assert_eq!(flags, GPU_ASSET_FILTER_ALPHA_SAFE);
                registered.push(id.to_owned());
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(registered.len(), 1);
        assert!(
            commands
                .iter()
                .all(|c| !matches!(c, SceneCommand::UploadTexture { .. }))
        );
        assert_eq!(commands.iter().filter(|c| matches!(c, SceneCommand::Sprite { destination: d, .. } if *d == destination)).count(), 2);
        let next = layers
            .scene_commands(mapping, &mut residency, &mut text)
            .unwrap();
        assert!(
            next.iter()
                .all(|c| !matches!(c, SceneCommand::UploadTexture { .. }))
        );
        layers.draws.clear();
        let released = layers
            .scene_commands(mapping, &mut residency, &mut text)
            .unwrap();
        assert!(released.iter().any(|c| matches!(c, SceneCommand::ReleaseResource { resource_id } if resource_id == &registered[0])));
    }

    #[test]
    fn transient_and_declined_uploads_are_preserved() {
        let mapping =
            StageCanvas::new(Extent2D::new(WIDTH, HEIGHT), Extent2D::new(1600, 1200)).unwrap();
        let mut layers = Layers::default();
        let destination = RectI::new(0, 0, 2, 2);
        for transient in [true, false] {
            let frame = TextureFrame::from_vec(2, 2, vec![255; 16]).unwrap();
            layers.texture(frame, destination, 1., transient);
        }
        let mut commands = layers
            .scene_commands(
                mapping,
                &mut SceneTextureResidency::default(),
                &mut super::super::make_text_scene().unwrap(),
            )
            .unwrap();
        let mut offers = 0;
        register_scaled_assets::<()>(
            mapping,
            &mut commands,
            |frame| layers.eligible(frame),
            |_, _, _, _, _| {
                offers += 1;
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(offers, 1);
        assert_eq!(
            commands
                .iter()
                .filter(|c| matches!(c, SceneCommand::UploadTexture { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn glyphs_follow_target_density_and_retain_interleaved_draw_order() {
        let mut layers = Layers::default();
        let mut residency = SceneTextureResidency::default();
        let rect = |id: &str| SceneCommand::Rect {
            id: id.into(),
            x: 0,
            y: 0,
            width: WIDTH,
            height: HEIGHT,
            rgba: [0, 0, 0, 128],
        };
        layers.draws.push(rect("background"));
        layers.text(TextSceneLayout {
            request: super::super::text_request("文字", 40, 30, 320., 24., 36.),
            translation: (40, 30),
            rgba: [255; 4],
            outline: None,
        });
        layers.draws.push(rect("overlay"));
        let mut max_height = 0;
        for (w, h) in [(WIDTH, HEIGHT), (3840, 2160)] {
            let mut text = super::super::make_text_scene().unwrap();
            let mapping =
                StageCanvas::new(Extent2D::new(WIDTH, HEIGHT), Extent2D::new(w, h)).unwrap();
            let commands = layers
                .scene_commands(mapping, &mut residency, &mut text)
                .unwrap();
            let order = commands
                .iter()
                .filter_map(|draw| match draw {
                    SceneCommand::Rect { id, .. } => Some(id.as_str()),
                    SceneCommand::GlyphRun { .. } => Some("glyph"),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(order.first().copied(), Some("background"));
            assert!(order.contains(&"glyph"));
            assert_eq!(order.last().copied(), Some("overlay"));
            let height = commands
                .iter()
                .filter_map(|draw| match draw {
                    SceneCommand::UploadGlyph { glyph, .. } => Some(glyph.height),
                    _ => None,
                })
                .max()
                .unwrap();
            assert!(height > max_height * 2);
            max_height = height;
        }
    }
}
