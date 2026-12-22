//! Renders the scene catalog to PNG images and writes a `manifest.json` describing them.
//!
//! ```text
//! cargo run -p gpui_visual_tests --features test-support --release --bin render_scenes -- [--out DIR] [--scene NAME]... [--scale FACTOR]...
//!     [--backdrop light|dark]...
//! ```
//!
//! Each option that may repeat narrows what is rendered; without it, everything is. Images go to
//! `DIR` (by default `target/visual-scenes/<os>`), named `<scene>[.<frame>]@<scale>x-<backdrop>.png`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context as _, Result, bail};
use gpui_visual_tests::{
    Backdrop, ImageEntry, Manifest, Platform, Runner, ScaleFactor, SceneEntry, SceneRenderer,
    SceneSpec, Variant, catalog,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// What to render, parsed from the command line.
struct Options {
    out: PathBuf,
    scenes: Vec<String>,
    scales: Vec<ScaleFactor>,
    backdrops: Vec<Backdrop>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut options = Options {
            out: PathBuf::from("target/visual-scenes").join(std::env::consts::OS),
            scenes: Vec::new(),
            scales: Vec::new(),
            backdrops: Vec::new(),
        };
        while let Some(arg) = args.next() {
            let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--out" => options.out = PathBuf::from(value()?),
                "--scene" => options.scenes.push(value()?),
                "--scale" => {
                    let value = value()?;
                    let scale = value
                        .trim_end_matches('x')
                        .parse()
                        .with_context(|| format!("{value} isn't a scale factor"))?;
                    options.scales.push(ScaleFactor(scale));
                }
                "--backdrop" => options.backdrops.push(match value()?.as_str() {
                    "light" => Backdrop::Light,
                    "dark" => Backdrop::Dark,
                    other => bail!("{other} isn't a backdrop: use light or dark"),
                }),
                other => bail!("unknown argument {other}"),
            }
        }
        Ok(options)
    }

    fn includes_scene(&self, scene: &SceneSpec) -> bool {
        self.scenes.is_empty() || self.scenes.iter().any(|name| name == scene.name.as_ref())
    }

    fn includes_variant(&self, variant: &Variant) -> bool {
        (self.scales.is_empty() || self.scales.contains(&variant.scale))
            && (self.backdrops.is_empty() || self.backdrops.contains(&variant.backdrop))
    }
}

fn run() -> Result<()> {
    let options = Options::parse(std::env::args().skip(1))?;
    let scenes: Vec<SceneSpec> = catalog()
        .into_iter()
        .filter(|scene| options.includes_scene(scene))
        .collect();
    if scenes.is_empty() {
        bail!("no scene is named {}", options.scenes.join(" or "));
    }
    fs::create_dir_all(&options.out)
        .with_context(|| format!("creating {}", options.out.display()))?;

    let mut renderer = SceneRenderer::new()?;
    let mut images = Vec::new();
    for scene in &scenes {
        for variant in scene
            .variants
            .iter()
            .filter(|variant| options.includes_variant(variant))
        {
            let rendered = renderer.render(scene, variant).with_context(|| {
                format!(
                    "rendering {} at {} on {}",
                    scene.name, variant.scale, variant.backdrop
                )
            })?;
            for image in rendered {
                let file = format!("{}.png", image.file_stem);
                save(&image.image, &options.out.join(&file))?;
                println!("{file}");
                images.push(ImageEntry {
                    file,
                    scene: scene.name.to_string(),
                    frame: image.frame.to_string(),
                    scale: variant.scale.0,
                    backdrop: variant.backdrop.to_string(),
                    width: image.image.width(),
                    height: image.image.height(),
                });
            }
        }
    }

    Manifest {
        platform: platform(),
        commit: std::env::var("GITHUB_SHA").ok(),
        runner: Runner::from_env(),
        scenes: scenes.iter().map(describe).collect(),
        images,
    }
    .write(&options.out)
}

fn save(image: &image::RgbaImage, path: &Path) -> Result<()> {
    image
        .save_with_format(path, image::ImageFormat::Png)
        .with_context(|| format!("writing {}", path.display()))
}

fn describe(scene: &SceneSpec) -> SceneEntry {
    SceneEntry {
        name: scene.name.to_string(),
        description: scene.description.to_string(),
        width: scene.size.width.as_f32(),
        height: scene.size.height.as_f32(),
        frames: scene
            .frames
            .iter()
            .map(|frame| frame.name.to_string())
            .collect(),
    }
}

/// The platform, renderer and text system the images come from.
fn platform() -> Platform {
    let (renderer, text_system) = cfg_select! {
        target_os = "macos" => ("Metal", "Core Text"),
        target_os = "windows" => ("Direct3D 11", "DirectWrite"),
        target_os = "linux" => ("wgpu", "cosmic-text"),
        _ => ("none", "none"),
    };
    Platform {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        renderer: renderer.to_string(),
        text_system: text_system.to_string(),
    }
}
