//! Untrusted parsing and rasterization run in a killable copy of the Rust
//! executable. A timed-out blocking task is not sufficient: it keeps running.
use crate::{Failure, MAX_INPUT, MAX_OUTPUT, MAX_PAGES, MAX_PIXELS, Result, config::Settings};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageDecoder, ImageEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Convert {
        data: String,
        filename: String,
        content_type: Option<String>,
    },
    Render {
        data: String,
        filename: String,
        content_type: Option<String>,
        directory: PathBuf,
    },
    Assemble {
        pages: Vec<String>,
    },
}

pub async fn call(settings: &Settings, request: Request) -> Result<Value> {
    let bytes = serde_json::to_vec(&request).map_err(|_| Failure("invalid_native_request"))?;
    let mut child = tokio::process::Command::new(&settings.native_binary)
        .arg("internal-helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Failure("native_conversion_failed"))?;
    let operation = async {
        let mut input = child
            .stdin
            .take()
            .ok_or(Failure("native_conversion_failed"))?;
        input
            .write_all(&bytes)
            .await
            .map_err(|_| Failure("native_conversion_failed"))?;
        drop(input);
        let output = child
            .stdout
            .take()
            .ok_or(Failure("native_conversion_failed"))?;
        let mut payload = Vec::new();
        output
            .take(MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut payload)
            .await
            .map_err(|_| Failure("native_conversion_failed"))?;
        if payload.len() > MAX_OUTPUT {
            return Err(Failure("converted_document_exceeds_limit"));
        }
        let status = child
            .wait()
            .await
            .map_err(|_| Failure("native_conversion_failed"))?;
        if !status.success() {
            return Err(Failure("native_conversion_failed"));
        }
        serde_json::from_slice(&payload).map_err(|_| Failure("invalid_native_output"))
    };
    let result = tokio::time::timeout(settings.native_timeout, operation)
        .await
        .unwrap_or(Err(Failure("conversion_deadline_exceeded")));
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    result
}

pub fn run() -> Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(12 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure("invalid_native_request"))?;
    if bytes.len() > 12 * 1024 * 1024 {
        return Err(Failure("input_exceeds_limit"));
    }
    let request: Request =
        serde_json::from_slice(&bytes).map_err(|_| Failure("invalid_native_request"))?;
    let result = match request {
        Request::Convert {
            data,
            filename,
            content_type,
        } => convert(&decode(&data)?, &filename, content_type.as_deref())?,
        Request::Render {
            data,
            filename,
            content_type,
            directory,
        } => render(
            &decode(&data)?,
            &filename,
            content_type.as_deref(),
            &directory,
        )?,
        Request::Assemble { pages } => assemble(pages)?,
    };
    let bytes = serde_json::to_vec(&result).map_err(|_| Failure("invalid_native_output"))?;
    if bytes.len() > MAX_OUTPUT {
        return Err(Failure("converted_document_exceeds_limit"));
    }
    std::io::stdout()
        .write_all(&bytes)
        .map_err(|_| Failure("native_output_unavailable"))
}

fn assemble(pages: Vec<String>) -> Result<Value> {
    use markkit::{ir::Node, structured::Element};
    use std::collections::BTreeMap;
    if pages.is_empty() || pages.len() > MAX_PAGES {
        return Err(Failure("page_limit_exceeded"));
    }
    let mut combined = markkit::doclang::parse("<doclang version='0.9'/>", &limits())
        .map_err(|_| Failure("invalid_doclang"))?;
    let mut children = Vec::new();
    for (index, xml) in pages.iter().enumerate() {
        let mut page =
            markkit::doclang::parse(xml, &limits()).map_err(|_| Failure("invalid_doclang"))?;
        let mut resolution = ["512".to_string(), "512".to_string()];
        let mut threads = BTreeMap::new();
        // Custom vocabularies are opaque. A foreign x:thread/x:location must
        // not be rewritten as a DocLang thread/location merely by local name.
        fn visit(nodes: &[Node], f: &mut impl FnMut(&Element)) {
            for node in nodes {
                if let Node::Element(e) = node {
                    if e.role() == "custom" {
                        continue;
                    }
                    f(e);
                    visit(&e.children, f);
                }
            }
        }
        visit(&page.nodes, &mut |e| {
            if e.role() == "default_resolution" {
                for (axis, name) in ["width", "height"].iter().enumerate() {
                    if let Some(v) = e.attributes.get(*name) {
                        resolution[axis] = v.clone();
                    }
                }
            }
            if e.role() == "thread"
                && let Some(old) = e.attributes.get("thread_id")
            {
                let next = (index * 1_000_000 + threads.len() + 1).to_string();
                threads.entry(old.clone()).or_insert(next);
            }
        });
        fn rewrite(
            nodes: &mut [Node],
            index: usize,
            resolution: &[String; 2],
            threads: &BTreeMap<String, String>,
        ) {
            for node in nodes {
                if let Node::Element(e) = node {
                    if e.role() == "custom" {
                        continue;
                    }
                    e.id = format!("p{index}-{}", e.id);
                    if matches!(e.role(), "thread" | "xref")
                        && let Some(old) = e.attributes.get("thread_id")
                        && let Some(new) = threads.get(old)
                    {
                        e.attributes.insert("thread_id".into(), new.clone());
                    }
                    let mut axis = 0;
                    for child in &mut e.children {
                        if let Node::Element(loc) = child
                            && loc.role() == "location"
                        {
                            loc.attributes
                                .entry("resolution".into())
                                .or_insert_with(|| resolution[axis % 2].clone());
                            axis += 1;
                        }
                    }
                    rewrite(&mut e.children, index, resolution, threads);
                }
            }
        }
        rewrite(&mut page.nodes, index, &resolution, &threads);
        let Some(Node::Element(mut root)) = page.nodes.pop() else {
            return Err(Failure("invalid_doclang"));
        };
        if root.role() != "doclang" || !page.nodes.is_empty() {
            return Err(Failure("invalid_doclang"));
        }
        // Retain the page's namespace declarations on a group, including foreign
        // extensions. Raw page artifacts retain its original head metadata.
        root.name = match root.name.rsplit_once(':') {
            Some((prefix, _)) => format!("{prefix}:group"),
            None => "group".into(),
        };
        root.attributes.remove("version");
        root.children
            .retain(|n| !matches!(n,Node::Element(e) if e.role()=="head"));
        if index > 0 {
            children.push(Node::Element(Element {
                name: "page_break".into(),
                attributes: BTreeMap::new(),
                children: vec![],
                id: format!("break-{index}"),
            }));
        }
        children.push(Node::Element(root));
    }
    if let Some(Node::Element(root)) = combined.nodes.first_mut() {
        root.children = children;
    }
    let xml = markkit::doclang::export(&combined, &limits())
        .map_err(|_| Failure("assembled_document_exceeds_limit"))?
        .xml;
    if xml.len() > MAX_INPUT {
        return Err(Failure("assembled_document_exceeds_limit"));
    }
    convert(xml.as_bytes(), "converted.dclg", None)
}

fn decode(data: &str) -> Result<Vec<u8>> {
    if data.len() > MAX_INPUT.div_ceil(3) * 4 {
        return Err(Failure("input_exceeds_limit"));
    }
    let bytes = STANDARD
        .decode(data)
        .map_err(|_| Failure("invalid_native_request"))?;
    if bytes.len() > MAX_INPUT {
        return Err(Failure("input_exceeds_limit"));
    }
    Ok(bytes)
}

pub fn limits() -> markkit::Limits {
    markkit::Limits::default()
        .max_input_size(MAX_INPUT)
        .max_output_size(MAX_OUTPUT)
        .max_nodes(250_000)
        .max_nesting_depth(128)
        .timeout(std::time::Duration::from_secs(90))
        .max_archive_entries(2000)
        .max_archive_entry_size(16 * 1024 * 1024)
        .max_archive_total_size(64 * 1024 * 1024)
        .max_pdf_pages(MAX_PAGES)
        .max_pdf_stream_size(128 * 1024 * 1024)
        .max_pdf_decoded_size(256 * 1024 * 1024)
}

pub fn convert(data: &[u8], filename: &str, content_type: Option<&str>) -> Result<Value> {
    let limits = limits();
    let parser = markkit::Markkit::builder()
        .limits(limits.clone())
        .track_sources(true)
        .pdf_layout(true)
        .build();
    let parsed = parser
        .parse_document_sync(
            data,
            markkit::DocumentHint {
                file_name: Some(filename),
                content_type,
            },
        )
        .map_err(|_| Failure("native_conversion_failed"))?;
    let projection =
        markkit::structured::projection_with_layout(&parsed.document, parsed.layout.as_ref());
    let exported = markkit::doclang::export(&parsed.document, &limits)
        .map_err(|_| Failure("native_conversion_failed"))?;
    Ok(
        json!({"document":parsed.document,"fragments":projection.fragments,"markdown":projection.markdown,
        "doclang":exported.xml,"export_warnings":exported.warnings,"format":parsed.format,
        "title":parsed.title,"warnings":parsed.warnings,"layout":parsed.layout}),
    )
}

pub fn is_pdf(data: &[u8], filename: &str, content_type: Option<&str>) -> bool {
    data.starts_with(b"%PDF-")
        || filename.to_ascii_lowercase().ends_with(".pdf")
        || content_type.is_some_and(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/pdf")
        })
}

fn render(
    data: &[u8],
    filename: &str,
    content_type: Option<&str>,
    directory: &Path,
) -> Result<Value> {
    // The parent supplies a private temporary directory. No source filename is
    // ever used as a host path, and the parent reads only fixed page-N names.
    std::fs::create_dir_all(directory).map_err(|_| Failure("page_storage_unavailable"))?;
    let mut pages = Vec::new();
    let mut total = 0usize;
    let mut save = |rgb: image::RgbImage| -> Result<()> {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|_| Failure("page_encoding_failed"))?;
        total = total.saturating_add(bytes.len());
        if bytes.len() > MAX_OUTPUT || total > 256 * 1024 * 1024 {
            return Err(Failure("page_artifacts_exceed_limit"));
        }
        std::fs::write(directory.join(format!("page-{}.png", pages.len())), bytes)
            .map_err(|_| Failure("page_storage_unavailable"))?;
        pages.push(json!({"width":rgb.width(),"height":rgb.height()}));
        Ok(())
    };
    if is_pdf(data, filename, content_type) {
        markkit::rasterize_pdf(
            data,
            &limits(),
            markkit::PdfRasterOptions::default(),
            |page| {
                let rgba = image::RgbaImage::from_raw(page.width, page.height, page.rgba)
                    .ok_or_else(|| markkit::Error::PdfExtract("invalid raster data".into()))?;
                save(flatten(rgba))
                    .map_err(|_| markkit::Error::PdfExtract("page artifact budget exceeded".into()))
            },
        )
        .map_err(|_| Failure("pdf_render_failed"))?;
    } else {
        let format = image::guess_format(data).map_err(|_| Failure("unsupported_image_format"))?;
        match format {
            image::ImageFormat::Png => {
                let decoder = image::codecs::png::PngDecoder::new(std::io::Cursor::new(data))
                    .map_err(|_| Failure("image_decode_failed"))?;
                if decoder
                    .is_apng()
                    .map_err(|_| Failure("image_decode_failed"))?
                {
                    return Err(Failure("animated_image_not_supported"));
                }
                save(decode_image(decoder)?)?;
            }
            image::ImageFormat::Jpeg => save(decode_image(
                image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(data))
                    .map_err(|_| Failure("image_decode_failed"))?,
            )?)?,
            image::ImageFormat::WebP => {
                let decoder = image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(data))
                    .map_err(|_| Failure("image_decode_failed"))?;
                if decoder.has_animation() {
                    return Err(Failure("animated_image_not_supported"));
                }
                save(decode_image(decoder)?)?;
            }
            image::ImageFormat::Tiff => {
                // Repoint the TIFF root IFD for each bounded page, then let the
                // reviewed image decoder own color/sample conversion. Never
                // silently retain only the first page of a multipage TIFF.
                let (pointer, width, offsets) = tiff_pages(data)?;
                for offset in offsets {
                    let mut page = data.to_vec();
                    for i in 0..width {
                        let shift = if data.starts_with(b"II") {
                            i * 8
                        } else {
                            (width - 1 - i) * 8
                        };
                        page[pointer + i] = (offset >> shift) as u8;
                    }
                    save(decode_image(
                        image::codecs::tiff::TiffDecoder::new(std::io::Cursor::new(page))
                            .map_err(|_| Failure("image_decode_failed"))?,
                    )?)?;
                }
            }
            _ => return Err(Failure("unsupported_image_format")),
        }
    }
    Ok(json!({"pages":pages}))
}

fn decode_image(mut decoder: impl ImageDecoder) -> Result<image::RgbImage> {
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(Failure("page_pixel_limit_exceeded"));
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 8);
    decoder
        .set_limits(limits)
        .map_err(|_| Failure("image_decode_limit"))?;
    let orientation = decoder
        .orientation()
        .map_err(|_| Failure("image_decode_failed"))?;
    let mut image =
        image::DynamicImage::from_decoder(decoder).map_err(|_| Failure("image_decode_failed"))?;
    image.apply_orientation(orientation);
    Ok(flatten(image.into_rgba8()))
}
fn flatten(rgba: image::RgbaImage) -> image::RgbImage {
    image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let a = u32::from(p[3]);
        image::Rgb(std::array::from_fn(|i| {
            ((u32::from(p[i]) * a + 255 * (255 - a) + 127) / 255) as u8
        }))
    })
}

fn tiff_pages(data: &[u8]) -> Result<(usize, usize, Vec<u64>)> {
    let little = data.starts_with(b"II");
    if !little && !data.starts_with(b"MM") {
        return Err(Failure("invalid_tiff"));
    }
    let read = |at: usize, n: usize| -> Result<u64> {
        let bytes = data
            .get(at..at.checked_add(n).ok_or(Failure("invalid_tiff"))?)
            .ok_or(Failure("invalid_tiff"))?;
        Ok(bytes.iter().enumerate().fold(0, |v, (i, b)| {
            v | (u64::from(*b) << if little { i * 8 } else { (n - 1 - i) * 8 })
        }))
    };
    let (pointer, width, count_width, entry_width) = match read(2, 2)? {
        42 => (4, 4, 2, 12),
        43 if read(4, 2)? == 8 && read(6, 2)? == 0 => (8, 8, 8, 20),
        _ => return Err(Failure("invalid_tiff")),
    };
    let mut offset = read(pointer, width)?;
    let mut seen = HashSet::new();
    let mut pages = Vec::new();
    while offset != 0 {
        if pages.len() >= MAX_PAGES || !seen.insert(offset) {
            return Err(Failure("page_limit_exceeded"));
        }
        let at = usize::try_from(offset).map_err(|_| Failure("invalid_tiff"))?;
        if at < pointer + width {
            return Err(Failure("invalid_tiff"));
        }
        let count = usize::try_from(read(at, count_width)?).map_err(|_| Failure("invalid_tiff"))?;
        let next = at
            .checked_add(count_width)
            .and_then(|v| {
                count
                    .checked_mul(entry_width)
                    .and_then(|n| v.checked_add(n))
            })
            .ok_or(Failure("invalid_tiff"))?;
        pages.push(offset);
        offset = read(next, width)?;
    }
    if pages.is_empty() {
        return Err(Failure("invalid_tiff"));
    }
    Ok((pointer, width, pages))
}
