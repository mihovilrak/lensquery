//! Conformance gate shared by every OCR backend.

use std::path::{Path, PathBuf};

use lensquery::ocr::{self, Engine, Ocr};
use lensquery::tess;

const ENGLISH_FIXTURES: [(&str, &[&str]); 6] = [
    ("hello_world.png", &["Hello World"]),
    (
        "invoice.png",
        &[
            "INVOICE",
            "Northwind Analytics",
            "Optical character",
            "1629.50",
        ],
    ),
    (
        "ui_panel.png",
        &[
            "Deployment Settings",
            "europe-west3",
            "cargo build",
            "Save changes",
        ],
    ),
    (
        "low_contrast_scan.png",
        &["archive", "eleven years", "44-119-B"],
    ),
    (
        "rotated_page.png",
        &["Meeting notes", "migration is scheduled", "platform team"],
    ),
    (
        "two_column.png",
        &[
            "Quarterly Field Report",
            "reservoirs recovered",
            "boreholes were drilled",
        ],
    ),
];

fn recognize(engine: &dyn Engine, path: &Path, lang: &str) -> Ocr {
    ocr::extract_text_with_engine(
        engine,
        path,
        lang,
        40.0,
        false,
        ocr::DEFAULT_THOROUGH_TRIGGER_WORDS,
    )
}

fn assert_phrases(engine: &dyn Engine, path: &Path, lang: &str, phrases: &[&str]) {
    let text = match recognize(engine, path, lang) {
        Ocr::Text(text) => text,
        other => panic!("{} returned {other:?}", path.display()),
    };
    for phrase in phrases {
        assert!(
            text.contains(phrase),
            "{} did not contain {phrase:?}; got {text:?}",
            path.display()
        );
    }
}

fn temporary_path(stem: &str) -> PathBuf {
    std::env::temp_dir().join(format!("lensquery_{stem}_{}.png", std::process::id()))
}

fn assert_backend_conformance(engine: &dyn Engine) {
    let fixtures = Path::new("tests/fixtures");
    for (name, phrases) in ENGLISH_FIXTURES {
        assert_phrases(engine, &fixtures.join(name), "eng", phrases);
    }

    let languages = tess::available_langs();
    if languages.iter().any(|lang| lang == "hrv") {
        assert_phrases(
            engine,
            &fixtures.join("croatian_text.png"),
            "eng+hrv",
            &[
                "Dobar dan",
                "izvještaja",
                "Čaša",
                "žuto",
                "ćevapi",
                "đak",
                "šuma",
            ],
        );
    }

    let blank = temporary_path("backend_blank");
    image::GrayImage::from_pixel(64, 64, image::Luma([255]))
        .save(&blank)
        .expect("write blank fixture");
    assert_eq!(recognize(engine, &blank, "eng"), Ocr::Empty);

    let corrupt = temporary_path("backend_corrupt");
    std::fs::write(&corrupt, b"not an image").expect("write corrupt fixture");
    assert_eq!(recognize(engine, &corrupt, "eng"), Ocr::Failed);

    let _ = std::fs::remove_file(blank);
    let _ = std::fs::remove_file(corrupt);
}

#[test]
fn tesseract_backend_conforms() {
    tess::init_process_env();
    let engine = ocr::engine("tesseract").expect("registered backend");
    if !engine.available() || !tess::available_langs().iter().any(|lang| lang == "eng") {
        eprintln!("skipping OCR backend conformance: Tesseract with eng is unavailable");
        return;
    }

    let probe = recognize(engine, Path::new("tests/fixtures/hello_world.png"), "eng");
    if probe == Ocr::Failed {
        engine.shutdown();
        if std::env::var_os("CI").is_some() {
            panic!("Tesseract was discovered in CI but could not load the eng pack");
        }
        eprintln!("skipping OCR backend conformance: Tesseract could not load eng");
        return;
    }

    assert_eq!(engine.name(), "tesseract");
    assert_eq!(engine.confidence_support(), ocr::ConfidenceSupport::PerWord);
    assert_backend_conformance(engine);
    engine.shutdown();
}
