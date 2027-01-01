//! pdfc-ocr as an out-of-tree OCR candidate for `benchmarks/study/ocr.py`.
//!
//! Usage: `pdfc-probe <page.png> <lang.traineddata>`; prints plain text. Quarter
//! turns are detected automatically, so the `{rotate}` placeholder is unused.
//! Run through the pipeline with `just eval-ocr-verify-pdfc`.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, image, model] = args.as_slice() else {
        return Err("usage: pdfc-probe <page.png> <lang.traineddata>".into());
    };
    let model = pdfc_ocr::Model::from_bytes(&std::fs::read(model)?)?;
    let image = pdfc_ocr::decode_image(&std::fs::read(image)?, &pdfc_ocr::Limits::default())?;
    let (page, _rotation) = pdfc_ocr::recognize_with(
        &model,
        &image,
        &pdfc_ocr::Options::default(),
        None,
        pdfc_ocr::Orientation::auto(),
    )?;
    print!("{}", page.text());
    Ok(())
}
