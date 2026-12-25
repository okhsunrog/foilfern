//! Port of libs/librepcb/core/export/graphicsexport.{h,cpp}.
//! SVG/resvg/svg2pdf implement formats; lopdf combines vector PDF pages.
use crate::drawing::{FONTS, svg_options};
use crate::{Drawing, Error, GraphicsSettings, Result};
use foilfern_core::{
    export::PageOrientation,
    fileio::{FilePath, file_utils},
    types::Point,
};
use kurbo::{Affine, Rect};
use std::path::Path;
use std::sync::{Arc, OnceLock};
/// Like `svg_options`, for the version of usvg which svg2pdf uses.
fn pdf_options() -> svg2pdf::usvg::Options<'static> {
    static DATABASE: OnceLock<Arc<svg2pdf::usvg::fontdb::Database>> = OnceLock::new();
    let load = || {
        let mut db = svg2pdf::usvg::fontdb::Database::new();
        for font in FONTS {
            db.load_font_data(font.to_vec());
        }
        db.load_system_fonts();
        Arc::new(db)
    };
    let mut options = svg2pdf::usvg::Options {
        fontdb: Arc::clone(DATABASE.get_or_init(load)),
        ..Default::default()
    };
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    options
}
struct PageLayout {
    svg: String,
    width: f64,
    height: f64,
    transform: Affine,
}
/// A display list with page-specific output settings.
#[derive(Debug, Clone)]
pub struct GraphicsPage {
    pub drawing: Drawing,
    pub settings: GraphicsSettings,
}
/// An encoded output; its name can acquire a page suffix for SVG/PNG.
#[derive(Debug, Clone)]
pub struct GraphicsFile {
    pub name: String,
    pub contents: Vec<u8>,
}
/// Stateless encoder with explicit metadata and a configurable raster budget.
#[derive(Debug, Clone)]
pub struct GraphicsExport {
    pub title: String,
    pub creator: String,
    pub max_pixels: u64,
}
impl Default for GraphicsExport {
    fn default() -> Self {
        Self {
            title: String::new(),
            creator: concat!("LibrePCB ", env!("CARGO_PKG_VERSION")).into(),
            max_pixels: 64_000_000,
        }
    }
}
impl GraphicsExport {
    /// Renders a drawing to a fixed-size PNG, fitting it without stretching.
    pub fn render_png(&self, page: &GraphicsPage, width: u32, height: u32) -> Result<Vec<u8>> {
        Ok(self
            .render_png_with_transform(&page.drawing, &page.settings, width, height, None)?
            .0)
    }

    /// Renders every page at the same scale and origin using their union bounds.
    pub fn render_matched_pngs(
        &self,
        drawings: &[Drawing],
        settings: &GraphicsSettings,
        width: u32,
        height: u32,
    ) -> Result<Vec<Vec<u8>>> {
        self.matched_pngs(drawings, settings, width, height)?
            .collect()
    }

    /// Frames all drawings together, then encodes each page as the caller requests it.
    pub fn matched_pngs<'a>(
        &'a self,
        drawings: &'a [Drawing],
        settings: &'a GraphicsSettings,
        width: u32,
        height: u32,
    ) -> Result<impl Iterator<Item = Result<Vec<u8>>> + 'a> {
        let bounds = drawings
            .iter()
            .try_fold(None, |union: Option<Rect>, drawing| {
                Ok::<_, Error>(match Self::drawing_bounds(&drawing.body())? {
                    Some(bounds) => Some(union.map_or(bounds, |old| old.union(bounds))),
                    None => union,
                })
            })?;
        Ok(drawings.iter().map(move |drawing| {
            self.render_png_with_bounds(drawing, settings, width, height, bounds)
                .map(|(png, _)| png)
        }))
    }

    /// Renders a model-coordinate region. The output is letterboxed as needed.
    pub fn render_region_png(
        &self,
        drawing: &Drawing,
        settings: &GraphicsSettings,
        min: Point,
        max: Point,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>> {
        Ok(self
            .render_png_with_transform(drawing, settings, width, height, Some((min, max)))?
            .0)
    }

    /// Also return the mapping from model millimeters (Y up) to PNG
    /// pixels (Y down), including the page layout and letterboxing.
    pub fn render_png_with_transform(
        &self,
        drawing: &Drawing,
        settings: &GraphicsSettings,
        width: u32,
        height: u32,
        region: Option<(Point, Point)>,
    ) -> Result<(Vec<u8>, Affine)> {
        let Some((min, max)) = region else {
            return self.render_png_with_bounds(drawing, settings, width, height, None);
        };
        let bounds = Rect::new(min.x.to_mm(), -max.y.to_mm(), max.x.to_mm(), -min.y.to_mm());
        if bounds.width() <= 0. || bounds.height() <= 0. {
            return Err(Error::Dimensions);
        }
        let settings = GraphicsSettings {
            margins: [0.; 4],
            paper: None,
            orientation: PageOrientation::Auto,
            scale: None,
            rotate: false,
            mirror: false,
            ..settings.clone()
        };
        self.render_png_with_bounds(drawing, &settings, width, height, Some(bounds))
    }

    fn render_png_with_bounds(
        &self,
        drawing: &Drawing,
        settings: &GraphicsSettings,
        width: u32,
        height: u32,
        bounds: Option<Rect>,
    ) -> Result<(Vec<u8>, Affine)> {
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > self.max_pixels {
            return Err(Error::Dimensions);
        }
        let layout = self.page_layout(drawing, settings, bounds)?;
        let tree = resvg::usvg::Tree::from_str(&layout.svg, &svg_options())
            .map_err(|error| Error::Svg(error.to_string()))?;
        let width = width as f32;
        let height = height as f32;
        let scale = (width / tree.size().width()).min(height / tree.size().height());
        let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(
            (width - tree.size().width() * scale) / 2.,
            (height - tree.size().height() * scale) / 2.,
        );
        let mut pixmap =
            resvg::tiny_skia::Pixmap::new(width as u32, height as u32).ok_or(Error::Dimensions)?;
        let c = settings.background;
        pixmap.fill(resvg::tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a));
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        let png = pixmap
            .encode_png()
            .map_err(|error| Error::Image(error.to_string()))?;
        // The SVG viewBox uses millimeters. The SVG tree uses CSS pixels
        // and the enclosing pixel transform fits that tree to the PNG.
        let mm_to_px = Affine::translate((f64::from(transform.tx), f64::from(transform.ty)))
            * Affine::scale_non_uniform(
                f64::from(scale) * f64::from(tree.size().width()) / layout.width,
                f64::from(scale) * f64::from(tree.size().height()) / layout.height,
            )
            * layout.transform
            * Affine::FLIP_Y;
        Ok((png, mm_to_px))
    }

    /// Native output names, resolved before any drawing or filesystem access.
    pub fn output_file_names(page_count: usize, name: &str) -> Result<Vec<String>> {
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !["svg", "png", "pdf", "jpg", "jpeg", "bmp"].contains(&ext.as_str()) {
            return Err(Error::UnsupportedFormat(name.into()));
        }
        if ext == "pdf" && page_count == 0 {
            return Err(Error::NoPages);
        }
        if ext == "pdf" {
            return Ok(vec![name.into()]);
        }
        Ok((0..page_count)
            .map(|i| {
                if page_count > 1 {
                    let path = Path::new(name);
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();
                    path.with_file_name(format!(
                        "{stem}{}.{}",
                        i + 1,
                        path.extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or_default()
                    ))
                    .to_string_lossy()
                    .into_owned()
                } else {
                    name.into()
                }
            })
            .collect())
    }

    pub fn generate(&self, pages: &[GraphicsPage], name: &str) -> Result<Vec<GraphicsFile>> {
        let names = Self::output_file_names(pages.len(), name)?;
        let ext = Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut result = Vec::new();
        let mut pdf_pages = Vec::new();
        for (i, page) in pages.iter().enumerate() {
            let PageLayout {
                svg,
                width,
                height,
                transform: page_transform,
            } = self.page_layout(&page.drawing, &page.settings, None)?;
            let out = names[if ext == "pdf" { 0 } else { i }].clone();
            let contents = match ext.as_str() {
                "svg" => svg.into_bytes(),
                "png" | "jpg" | "jpeg" | "bmp" => {
                    let w = (width * f64::from(page.settings.dpi) / 25.4)
                        .round()
                        .max(1.);
                    let h = (height * f64::from(page.settings.dpi) / 25.4)
                        .round()
                        .max(1.);
                    if !w.is_finite()
                        || !h.is_finite()
                        || w > f64::from(i32::MAX)
                        || h > f64::from(i32::MAX)
                        || w * h > self.max_pixels as f64
                    {
                        return Err(Error::Dimensions);
                    }
                    // Check Vello's dimension limit before allocating a buffer.
                    let areas = page.drawing.filled_areas();
                    if areas.is_some() && (w > f64::from(u16::MAX) || h > f64::from(u16::MAX)) {
                        return Err(Error::Dimensions);
                    }
                    let mut pixmap = resvg::tiny_skia::Pixmap::new(w as u32, h as u32)
                        .ok_or(Error::Dimensions)?;
                    if let Some(areas) = areas {
                        let color = |c: foilfern_core::types::Color| {
                            foilfern_canvas::peniko::Color::from_rgba8(c.r, c.g, c.b, c.a)
                        };
                        foilfern_canvas::render::rasterize_filled_paths(
                            areas.iter().map(|area| (&area.path, color(area.color))),
                            Affine::scale_non_uniform(w / width, h / height)
                                * page_transform
                                * Affine::FLIP_Y,
                            (w as u32, h as u32),
                            color(page.settings.background),
                            pixmap.data_mut(),
                        )?;
                    } else {
                        let tree = resvg::usvg::Tree::from_str(&svg, &svg_options())
                            .map_err(|e| Error::Svg(e.to_string()))?;
                        let transform = resvg::tiny_skia::Transform::from_scale(
                            w as f32 / tree.size().width(),
                            h as f32 / tree.size().height(),
                        );
                        resvg::render(&tree, transform, &mut pixmap.as_mut());
                    }
                    if ext == "png" {
                        pixmap
                            .encode_png()
                            .map_err(|e| Error::Image(e.to_string()))?
                    } else {
                        // Match the existing scene exporter: formats without
                        // alpha retain the premultiplied RGB channels.
                        let pixels = pixmap
                            .data()
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .flat_map(|pixel| pixel[..3].iter().copied())
                            .collect();
                        let image = image::RgbImage::from_raw(w as u32, h as u32, pixels)
                            .ok_or(Error::Dimensions)?;
                        let mut encoded = std::io::Cursor::new(Vec::new());
                        image
                            .write_to(
                                &mut encoded,
                                if ext == "bmp" {
                                    image::ImageFormat::Bmp
                                } else {
                                    image::ImageFormat::Jpeg
                                },
                            )
                            .map_err(|error| Error::Image(error.to_string()))?;
                        encoded.into_inner()
                    }
                }
                "pdf" => {
                    let tree = svg2pdf::usvg::Tree::from_str(&svg, &pdf_options())
                        .map_err(|e| Error::Svg(e.to_string()))?;
                    let pdf = svg2pdf::to_pdf(
                        &tree,
                        svg2pdf::ConversionOptions::default(),
                        svg2pdf::PageOptions { dpi: 96. },
                    )
                    .map_err(|e| Error::Pdf(e.to_string()))?;
                    pdf_pages.push(pdf);
                    continue;
                }
                _ => return Err(Error::UnsupportedFormat(name.into())),
            };
            result.push(GraphicsFile {
                name: out,
                contents,
            });
        }
        if ext == "pdf" {
            result.push(GraphicsFile {
                name: name.into(),
                contents: self.merge_pdf(pdf_pages)?,
            });
        }
        Ok(result)
    }
    pub fn write(&self, pages: &[GraphicsPage], path: &FilePath) -> Result<Vec<FilePath>> {
        let files = self.generate(pages, path.as_str())?;
        let mut written = Vec::new();
        for file in files {
            let path = FilePath::new(file.name).ok_or(Error::Dimensions)?;
            file_utils::write_file(&path, &file.contents)?;
            written.push(path);
        }
        Ok(written)
    }
    /// Computes a tight visible-content crop, then applies page transform,
    /// orientation, margins and either explicit scale or fit-to-page.
    pub fn page_svg(&self, page: &GraphicsPage) -> Result<(String, f64, f64)> {
        let layout = self.page_layout(&page.drawing, &page.settings, None)?;
        Ok((layout.svg, layout.width, layout.height))
    }
    fn drawing_bounds(body: &str) -> Result<Option<Rect>> {
        let source = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"1000\" height=\"1000\"><g id=\"content\">{body}</g></svg>"
        );
        let tree = resvg::usvg::Tree::from_str(&source, &svg_options())
            .map_err(|e| Error::Svg(e.to_string()))?;
        Ok(tree
            .node_by_id("content")
            .map(|g| g.abs_stroke_bounding_box())
            .map(|r| {
                Rect::new(
                    f64::from(r.left()),
                    f64::from(r.top()),
                    f64::from(r.right()),
                    f64::from(r.bottom()),
                )
            }))
    }

    fn page_layout(
        &self,
        drawing: &Drawing,
        settings: &GraphicsSettings,
        bounds: Option<Rect>,
    ) -> Result<PageLayout> {
        if settings.dpi == 0 || settings.margins.iter().any(|m| !m.is_finite() || *m < 0.) {
            return Err(Error::Dimensions);
        }
        let body = drawing.body();
        let bbox = match bounds {
            Some(bounds) => bounds,
            None => Self::drawing_bounds(&body)?.unwrap_or(Rect::new(0., 0., 1., 1.)),
        };
        // Ensure even a page containing only a point/line has a positive extent.
        let bbox = if bbox.width() <= 0. || bbox.height() <= 0. {
            bbox.inflate(0.5, 0.5)
        } else {
            bbox
        };
        let rotation = if settings.rotate {
            Affine::new([0., -1., 1., 0., 0., 0.])
        } else {
            Affine::IDENTITY
        };
        let mirror = if settings.mirror {
            Affine::FLIP_X
        } else {
            Affine::IDENTITY
        };
        let size_scale = settings.scale.unwrap_or(1.);
        if !size_scale.is_finite() || size_scale <= 0. {
            return Err(Error::Dimensions);
        }
        let source_transform = rotation * mirror * Affine::scale(size_scale);
        let transformed = source_transform.transform_rect_bbox(bbox);
        let [left, top, right, bottom] = settings.margins;
        let paper = settings.paper_size()?;
        let (mut w, mut h) = paper.unwrap_or((
            transformed.width() + left + right,
            transformed.height() + top + bottom,
        ));
        let landscape = match settings.orientation {
            PageOrientation::Auto => transformed.width() >= transformed.height(),
            PageOrientation::Landscape => true,
            PageOrientation::Portrait => false,
        };
        if (w >= h) != landscape {
            std::mem::swap(&mut w, &mut h);
        }
        let available = (w - left - right, h - top - bottom);
        if !w.is_finite() || !h.is_finite() || available.0 <= 0. || available.1 <= 0. {
            return Err(Error::Dimensions);
        }
        let fit = if settings.scale.is_some() {
            1.
        } else {
            (available.0 / transformed.width()).min(available.1 / transformed.height())
        };
        let center = bbox.center();
        let transform = Affine::translate((left + available.0 / 2., top + available.1 / 2.))
            * source_transform
            * Affine::scale(fit)
            * Affine::translate((-center.x, -center.y));
        let c = transform.as_coeffs();
        let background = if settings.background.a > 0 {
            format!(
                "<rect width=\"{w}\" height=\"{h}\" fill=\"#{:02x}{:02x}{:02x}\" fill-opacity=\"{}\"/>",
                settings.background.r,
                settings.background.g,
                settings.background.b,
                f64::from(settings.background.a) / 255.
            )
        } else {
            String::new()
        };
        let title = svg::node::element::Title::new(self.title.clone());
        let content = format!(
            "<g transform=\"matrix({} {} {} {} {} {})\">{body}</g>",
            c[0], c[1], c[2], c[3], c[4], c[5]
        );
        let content = if bounds.is_some() {
            format!(
                "<defs><clipPath id=\"page_crop\"><rect width=\"{w}\" height=\"{h}\"/></clipPath></defs><g clip-path=\"url(#page_crop)\">{content}</g>"
            )
        } else {
            content
        };
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{w}mm\" height=\"{h}mm\" viewBox=\"0 0 {w} {h}\">{title}{background}{content}</svg>"
        );
        Ok(PageLayout {
            svg,
            width: w,
            height: h,
            transform,
        })
    }
    fn merge_pdf(&self, buffers: Vec<Vec<u8>>) -> Result<Vec<u8>> {
        use lopdf::{Document, Object, dictionary};
        let mut output = Document::with_version("1.7");
        let pages_id = output.new_object_id();
        let mut pages = Vec::new();
        for bytes in buffers {
            let mut document = Document::load_mem(&bytes).map_err(|e| Error::Pdf(e.to_string()))?;
            document.renumber_objects_with(output.max_id + 1);
            let ids: Vec<_> = document.get_pages().into_values().collect();
            for id in ids {
                document
                    .get_object_mut(id)
                    .and_then(Object::as_dict_mut)
                    .map_err(|e| Error::Pdf(e.to_string()))?
                    .set("Parent", pages_id);
                pages.push(Object::Reference(id));
            }
            output.max_id = document.max_id;
            output.objects.extend(document.objects);
        }
        let count = i64::try_from(pages.len()).map_err(|_| Error::Dimensions)?;
        output.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {"Type"=>"Pages","Kids"=>pages,"Count"=>count}),
        );
        let catalog = output.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages_id});
        output.trailer.set("Root", catalog);
        let text = |s: &str| {
            let mut bytes = vec![0xfe, 0xff];
            for c in s.encode_utf16() {
                bytes.extend(c.to_be_bytes());
            }
            Object::string_literal(bytes)
        };
        let info = output
            .add_object(dictionary! {"Title"=>text(&self.title),"Creator"=>text(&self.creator)});
        output.trailer.set("Info", info);
        output.prune_objects();
        let mut bytes = Vec::new();
        output
            .save_to(&mut bytes)
            .map_err(|e| Error::Pdf(e.to_string()))?;
        Ok(bytes)
    }
}
