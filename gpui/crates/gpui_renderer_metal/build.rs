#![allow(clippy::disallowed_methods, reason = "build scripts are exempt")]

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use cbindgen::Config;

#[cfg(not(feature = "runtime_shaders"))]
const SHADER_DIGEST_FILE: &str = "shaders.sha256";

/// Builds that target Apple platforms embed compiled Metal shaders.
///
/// On macOS they are compiled with `xcrun metal` and `xcrun metallib`. Other hosts
/// (e.g. cross-compiling from Linux) have no Metal toolchain, so set `GPUI_SHADERS_DIR`
/// to a directory containing `shaders.metallib` (and optional `shaders.sha256` digest)
/// from `gpui_renderer_metal`'s `OUT_DIR` in a macOS build, or enable the
/// `runtime_shaders` feature to stitch `scene.h` and `shaders.metal` on any host.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/shaders.metal");
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    println!("cargo:rerun-if-env-changed=GPUI_SHADERS_DIR");

    let targets_apple =
        env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| matches!(os.as_str(), "macos" | "ios"));
    if !targets_apple {
        return;
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set"));

    // docs.rs builds Apple targets on a Linux host, which has no Metal compiler.
    // Rustdoc only needs the files that `metal_renderer` includes to exist.
    if env::var_os("DOCS_RS").is_some() {
        write_placeholder_shaders(&out_dir);
        return;
    }

    let crate_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let shader_path = crate_dir.join("src/shaders.metal");
    let header_path = generate_shader_bindings(&crate_dir, &out_dir);

    #[cfg(feature = "runtime_shaders")]
    {
        emit_stitched_shaders(&header_path, &shader_path, &out_dir);
    }

    #[cfg(not(feature = "runtime_shaders"))]
    {
        let target_platform = metal_target_platform();
        let expected_digest = compute_shader_digest(target_platform, &header_path, &shader_path);

        if let Some(shaders_dir) = env::var_os("GPUI_SHADERS_DIR") {
            copy_precompiled_shaders(Path::new(&shaders_dir), &out_dir, &expected_digest);
            return;
        }

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            apple_build::compile_metal_shaders(&header_path, &shader_path, &out_dir);
            let digest_path = out_dir.join(SHADER_DIGEST_FILE);
            fs::write(&digest_path, format!("{expected_digest}\n")).unwrap_or_else(|error| {
                panic!("Failed to write {}: {error}", digest_path.display())
            });
        }

        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            let debug_assertions = env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some();
            if debug_assertions {
                write_placeholder_shaders(&out_dir);
            } else {
                panic!(
                    "Release builds for Apple targets compile Metal shaders with xcrun metal, \
                     which only runs on macOS. Set GPUI_SHADERS_DIR to a directory containing \
                     shaders.metallib (matching shader digest {expected_digest}, release \
                     shaders-metal-{}) from gpui_renderer_metal's OUT_DIR in a macOS build.",
                    &expected_digest[..12],
                );
            }
        }
    }
}

#[cfg(not(feature = "runtime_shaders"))]
fn metal_target_platform() -> &'static str {
    let target_os =
        env::var("CARGO_CFG_TARGET_OS").expect("Cargo sets CARGO_CFG_TARGET_OS for build scripts");
    let target_env = env::var("CARGO_CFG_TARGET_ENV")
        .expect("Cargo sets CARGO_CFG_TARGET_ENV for build scripts");
    match (target_os.as_str(), target_env.as_str()) {
        ("macos", _) => "macos",
        ("ios", "sim") => "ios-sim",
        ("ios", "") => "ios",
        _ => panic!(
            "unsupported Metal shader target: target_os={target_os}, target_env={target_env}"
        ),
    }
}

#[cfg(not(feature = "runtime_shaders"))]
fn copy_precompiled_shaders(shaders_dir: &Path, out_dir: &Path, expected_digest: &str) {
    println!("cargo:rerun-if-changed={}", shaders_dir.display());
    let digest_path = shaders_dir.join(SHADER_DIGEST_FILE);
    if digest_path.is_file() {
        let actual = fs::read_to_string(&digest_path)
            .unwrap_or_else(|error| panic!("Failed to read {}: {error}", digest_path.display()));
        let actual = actual.trim();
        assert_eq!(
            actual,
            expected_digest,
            "Precompiled Metal shaders in {} are stale (expected digest {expected_digest}, found {actual}). \
             Update GPUI_SHADERS_DIR to release shaders-metal-{}",
            shaders_dir.display(),
            &expected_digest[..12],
        );
    }
    let source = shaders_dir.join("shaders.metallib");
    fs::copy(&source, out_dir.join("shaders.metallib")).unwrap_or_else(|error| {
        panic!(
            "Failed to copy {} from GPUI_SHADERS_DIR: {error}",
            source.display()
        )
    });
}

/// Computes a line-ending-independent SHA-256 hex digest over the Metal target
/// platform, generated `scene.h`, and `shaders.metal` so precompiled
/// `shaders.metallib` archives are verified against the exact shader inputs.
#[cfg(not(feature = "runtime_shaders"))]
fn compute_shader_digest(target_platform: &str, header_path: &Path, shader_path: &Path) -> String {
    let header_bytes = fs::read(header_path)
        .unwrap_or_else(|error| panic!("Failed to read {}: {error}", header_path.display()));
    let shader_bytes = fs::read(shader_path)
        .unwrap_or_else(|error| panic!("Failed to read {}: {error}", shader_path.display()));
    let mut input =
        Vec::with_capacity(target_platform.len() + 1 + header_bytes.len() + 1 + shader_bytes.len());
    input.extend_from_slice(target_platform.as_bytes());
    input.push(0);
    input.extend(header_bytes.into_iter().filter(|&b| b != b'\r'));
    input.push(0);
    input.extend(shader_bytes.into_iter().filter(|&b| b != b'\r'));
    sha256_hex(&input)
}

#[cfg(not(feature = "runtime_shaders"))]
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64) * 8;
    let mut padded = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for word in state {
        use std::fmt::Write as _;
        write!(&mut out, "{word:08x}").unwrap();
    }
    out
}

/// Lets debug and docs builds for Apple targets succeed on hosts without `xcrun metal`.
/// The resulting binary cannot create a Metal renderer.
fn write_placeholder_shaders(out_dir: &Path) {
    for name in ["shaders.metallib", "stitched_shaders.metal"] {
        let path = out_dir.join(name);
        fs::write(&path, [])
            .unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
    }
}

fn generate_shader_bindings(crate_dir: &Path, out_dir: &Path) -> PathBuf {
    let output_path = out_dir.join("scene.h");
    let gpui_dir = find_gpui_crate_dir();

    let mut config = Config {
        include_guard: Some("SCENE_H".into()),
        language: cbindgen::Language::C,
        no_includes: true,
        ..Default::default()
    };
    config.export.include.extend([
        "Bounds".into(),
        "Corners".into(),
        "Edges".into(),
        "Size".into(),
        "Pixels".into(),
        "Hsla".into(),
        "ContentMask".into(),
        "Uniforms".into(),
        "AtlasTile".into(),
        "GlobalInputIndex".into(),
        "PathTileInputIndex".into(),
        "PathTile".into(),
        "PathCurve".into(),
        "PathPaint".into(),
        "ShadowInputIndex".into(),
        "Shadow".into(),
        "QuadInputIndex".into(),
        "Underline".into(),
        "UnderlineInputIndex".into(),
        "Quad".into(),
        "BorderStyle".into(),
        "SpriteInputIndex".into(),
        "MonochromeSprite".into(),
        "PolychromeSprite".into(),
        "SurfaceInputIndex".into(),
        "SurfaceBounds".into(),
        "TransformationMatrix".into(),
    ]);
    config.no_includes = true;
    config.enumeration.prefix_with_name = true;

    let mut builder = cbindgen::Builder::new();

    // Source files from gpui that define types used in shaders
    let gpui_src_paths = [
        gpui_dir.join("src/scene.rs"),
        gpui_dir.join("src/path.rs"),
        gpui_dir.join("src/transformation.rs"),
        gpui_dir.join("src/geometry.rs"),
        gpui_dir.join("src/color.rs"),
        gpui_dir.join("src/atlas.rs"),
    ];

    // Source files from this crate
    let local_src_paths = [crate_dir.join("src/metal_renderer.rs")];

    for src_path in gpui_src_paths.iter().chain(local_src_paths.iter()) {
        println!("cargo:rerun-if-changed={}", src_path.display());
        builder = builder.with_src(src_path);
    }

    builder
        .with_config(config)
        .generate()
        .expect("Unable to generate bindings")
        .write_to_file(&output_path);

    output_path
}

/// Returns the source directory of the `gpui` package that Cargo resolved,
/// including one replaced with `[patch]`.
///
/// `gpui` declares `links = "gpui"`, and its build script passes its
/// manifest directory as `root` metadata, which Cargo exposes here as
/// `DEP_GPUI_ROOT`. A build script must not run `cargo metadata` instead:
/// the outer Cargo holds the package cache lock that the nested command
/// waits for.
fn find_gpui_crate_dir() -> PathBuf {
    println!("cargo::rerun-if-env-changed=DEP_GPUI_ROOT");
    let root = env::var_os("DEP_GPUI_ROOT")
        .expect("gpui's build script passes its source directory as `root` metadata");
    PathBuf::from(root)
}

/// To enable runtime compilation, we need to "stitch" the shaders file with the generated header
/// so that it is self-contained.
#[cfg(feature = "runtime_shaders")]
fn emit_stitched_shaders(header_path: &Path, shader_path: &Path, out_dir: &Path) {
    let header_contents = fs::read_to_string(header_path)
        .unwrap_or_else(|error| panic!("Failed to read {}: {error}", header_path.display()));
    let shader_contents = fs::read_to_string(shader_path)
        .unwrap_or_else(|error| panic!("Failed to read {}: {error}", shader_path.display()));
    let stitched_contents = format!("{header_contents}\n{shader_contents}");
    let out_path = out_dir.join("stitched_shaders.metal");
    fs::write(&out_path, stitched_contents)
        .unwrap_or_else(|error| panic!("Failed to write {}: {error}", out_path.display()));
}

#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(feature = "runtime_shaders")
))]
mod apple_build {
    use std::{
        env,
        ffi::OsString,
        path::Path,
        process::{self, Command},
    };

    pub(super) fn compile_metal_shaders(header_path: &Path, shader_path: &Path, out_dir: &Path) {
        println!("cargo:rerun-if-env-changed=SDKROOT");
        println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");

        // Build scripts run on the host, so the target platform must come from
        // Cargo's environment rather than `cfg!`. The target environment, not the
        // target name, identifies simulators: `x86_64-apple-ios` has no `-sim` suffix.
        let target_os = env::var("CARGO_CFG_TARGET_OS")
            .expect("Cargo sets CARGO_CFG_TARGET_OS for build scripts");
        let target_env = env::var("CARGO_CFG_TARGET_ENV")
            .expect("Cargo sets CARGO_CFG_TARGET_ENV for build scripts");
        let (sdk, minimum_version_argument) = match (target_os.as_str(), target_env.as_str()) {
            ("macos", _) => ("macosx", "-mmacosx-version-min=12.0"),
            ("ios", "sim") => ("iphonesimulator", "-mios-simulator-version-min=15.0"),
            ("ios", "") => ("iphoneos", "-mios-version-min=15.0"),
            _ => {
                println!(
                    "cargo::error=unsupported Metal shader target: target_os={target_os}, target_env={target_env}"
                );
                process::exit(1);
            }
        };

        let sdk = if target_os == "macos" {
            env::var_os("SDKROOT").unwrap_or_else(|| OsString::from(sdk))
        } else {
            OsString::from(sdk)
        };

        let air_output_path = out_dir.join("shaders.air");
        let metallib_output_path = out_dir.join("shaders.metallib");

        // The metal compiler records the resolved absolute path of its input
        // unconditionally. Compile a copy staged in OUT_DIR so the recorded
        // location is the build's canonical output directory, never the
        // checkout (corgi rejects artifacts that embed the build path).
        let staged_shader_path = out_dir.join("shaders.metal");
        std::fs::copy(shader_path, &staged_shader_path).unwrap();

        // When targeting macOS 12+, both `metal` and `metallib` also record
        // their working directory in the metallib. Run them from OUT_DIR so
        // that path isn't the checkout either.
        let output = Command::new("xcrun")
            .current_dir(out_dir)
            .arg("-sdk")
            .arg(&sdk)
            .args([
                "metal",
                "-gline-tables-only",
                minimum_version_argument,
                "-MO",
                "-c",
            ])
            .arg(&staged_shader_path)
            .args(["-include", header_path.to_str().unwrap(), "-o"])
            .arg(&air_output_path)
            .output()
            .unwrap();

        if !output.status.success() {
            println!(
                "cargo::error=metal shader compilation failed:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            process::exit(1);
        }

        let output = Command::new("xcrun")
            .current_dir(out_dir)
            .arg("-sdk")
            .arg(&sdk)
            .arg("metallib")
            .arg(&air_output_path)
            .arg("-o")
            .arg(metallib_output_path)
            .output()
            .unwrap();

        if !output.status.success() {
            println!(
                "cargo::error=metallib compilation failed:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            process::exit(1);
        }

        // Nothing reads the .air intermediate after this point.
        std::fs::remove_file(&air_output_path).unwrap();
    }
}
