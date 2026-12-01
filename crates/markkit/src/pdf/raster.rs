//! Page-content-only rendering. Reuse the same stream preflight as OCR; a
//! renderer must never bypass the parser's decoded-image and stream budgets.
//! Deadlines are cooperative; service hosts add a hard subprocess deadline.
use crate::{Error, Limits, limits::Budget};
use hayro::{
    PixmapSettings, RenderCache, RenderSettings,
    hayro_interpret::{InterpreterSettings, RenderContent},
};

/// Explicit rasterization limits, independent of semantic document geometry.
#[derive(Clone, Copy, Debug)]
pub struct PdfRasterOptions {
    /// Pixels per PDF point (2 means 144 DPI).
    pub scale: f32,
    /// Maximum pixels allocated for one page before rendering starts.
    pub max_pixels: u64,
}
impl Default for PdfRasterOptions {
    fn default() -> Self {
        Self {
            scale: 2.,
            max_pixels: 24_000_000,
        }
    }
}

/// One source page, with opaque paper-white RGBA pixels.
pub struct RasterPage {
    /// Zero-based page index.
    pub index: usize,
    /// Raster width.
    pub width: u32,
    /// Raster height.
    pub height: u32,
    /// Row-major RGBA, four bytes per pixel.
    pub rgba: Vec<u8>,
}

/// Render every page under explicit input, decoded-stream, page, pixel and time
/// limits. Annotations and form widgets are excluded. The trusted sink receives
/// one page at a time so callers need not retain the whole document's rasters.
pub fn rasterize_pdf(
    bytes: &[u8],
    limits: &Limits,
    options: PdfRasterOptions,
    mut sink: impl FnMut(RasterPage) -> crate::Result<()>,
) -> crate::Result<usize> {
    if bytes.len() > limits.max_input_size {
        return Err(Error::ResourceLimit(crate::LimitExceeded::new(
            crate::LimitKind::MaxInputSize,
            "PDF input exceeds max_input_size",
        )));
    }
    if !options.scale.is_finite()
        || options.scale <= 0.
        || options.scale > 8.
        || options.max_pixels == 0
    {
        return Err(Error::PdfExtract("invalid raster configuration".into()));
    }
    let clock = Budget::new(limits);
    super::guard::preflight_render(
        bytes,
        limits.max_pdf_stream_size,
        limits.max_pdf_decoded_size,
    )
    .map_err(super::prescan_error)?;
    clock.check_time()?;
    let pdf = hayro_syntax::Pdf::new(bytes.to_vec())
        .map_err(|_| Error::PdfExtract("malformed PDF page tree".into()))?;
    if pdf.pages().is_empty() || pdf.pages().len() > limits.max_pdf_pages {
        return Err(Error::PdfExtract("PDF page count exceeds budget".into()));
    }
    let cache = RenderCache::new();
    for (index, page) in pdf.pages().iter().enumerate() {
        clock.check_time()?;
        let (w, h) = page.render_dimensions();
        if !w.is_finite() || !h.is_finite() || w <= 0. || h <= 0. {
            return Err(Error::PdfExtract("invalid PDF page dimensions".into()));
        }
        let wf = (f64::from(w) * f64::from(options.scale)).ceil();
        let hf = (f64::from(h) * f64::from(options.scale)).ceil();
        if wf > f64::from(u32::MAX)
            || hf > f64::from(u32::MAX)
            || wf * hf > options.max_pixels as f64
            || wf * hf * 4. > limits.max_pdf_stream_size as f64
        {
            return Err(Error::ResourceLimit(crate::LimitExceeded::new(
                crate::LimitKind::MaxPdfStreamSize,
                "PDF raster exceeds pixel or memory budget",
            )));
        }
        let (width, height) = (wf as u32, hf as u32);
        let sx = (width as f32 + 0.001) / w;
        let sy = (height as f32 + 0.001) / h;
        if !sx.is_finite()
            || !sy.is_finite()
            || (w * sx) as u32 != width
            || (h * sy) as u32 != height
        {
            return Err(Error::PdfExtract("invalid raster scale".into()));
        }
        let pixmap = hayro::render(
            page,
            &cache,
            &InterpreterSettings {
                render_content: RenderContent::PAGE,
                ..Default::default()
            },
            &RenderSettings {
                force_image_interpolation: true,
                ..Default::default()
            },
            &PixmapSettings {
                x_scale: sx,
                y_scale: sy,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );
        clock.check_time()?;
        let rgba = pixmap.data_as_u8_slice();
        if rgba.len() != width as usize * height as usize * 4 {
            return Err(Error::PdfExtract("unexpected raster dimensions".into()));
        }
        sink(RasterPage {
            index,
            width,
            height,
            rgba: rgba.to_vec(),
        })?;
    }
    Ok(pdf.pages().len())
}
