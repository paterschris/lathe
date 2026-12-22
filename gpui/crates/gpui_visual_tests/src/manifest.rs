use std::{fs, path::Path};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

/// The name of the manifest `render_scenes` writes next to its images.
pub const MANIFEST_FILE: &str = "manifest.json";

/// What `render_scenes` rendered, and where and from which commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub platform: Platform,
    /// The commit the images were rendered from, when CI provides it.
    pub commit: Option<String>,
    /// The CI runner image, when the images were rendered on a GitHub-hosted runner. A change
    /// of runner image can change pixels without any change to GPUI.
    pub runner: Option<Runner>,
    pub scenes: Vec<SceneEntry>,
    pub images: Vec<ImageEntry>,
}

/// The platform, renderer and text system the images come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Platform {
    pub os: String,
    pub arch: String,
    pub renderer: String,
    pub text_system: String,
}

/// A GitHub-hosted runner image, from the runner's `ImageOS` and `ImageVersion` variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runner {
    pub image_os: String,
    pub image_version: String,
}

/// A scene in the catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneEntry {
    pub name: String,
    pub description: String,
    pub width: f32,
    pub height: f32,
    pub frames: Vec<String>,
}

/// One rendered image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageEntry {
    /// The image's file name, which is unique within a manifest.
    pub file: String,
    pub scene: String,
    pub frame: String,
    pub scale: f32,
    pub backdrop: String,
    pub width: u32,
    pub height: u32,
}

impl Manifest {
    /// Reads the manifest in `directory`.
    pub fn read(directory: &Path) -> Result<Self> {
        let path = directory.join(MANIFEST_FILE);
        let json =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&json).with_context(|| format!("parsing {}", path.display()))
    }

    /// Writes the manifest into `directory`.
    pub fn write(&self, directory: &Path) -> Result<()> {
        let path = directory.join(MANIFEST_FILE);
        fs::write(&path, serde_json::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

impl Runner {
    /// The runner image from the environment, if this is a GitHub-hosted runner.
    pub fn from_env() -> Option<Self> {
        Some(Self {
            image_os: std::env::var("ImageOS").ok()?,
            image_version: std::env::var("ImageVersion").ok()?,
        })
    }
}
