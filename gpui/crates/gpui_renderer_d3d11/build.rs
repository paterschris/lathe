#![allow(clippy::disallowed_methods, reason = "build scripts are exempt")]

use std::{
    env, fs,
    path::{Path, PathBuf},
};

const SHADER_MODULES: [&str; 8] = [
    "quad",
    "opaque_quad",
    "shadow",
    "path_tile",
    "underline",
    "monochrome_sprite",
    "subpixel_sprite",
    "polychrome_sprite",
];

/// Pairs of (entry point suffix, compiled file suffix).
const SHADER_STAGES: [(&str, &str); 2] = [("vertex", "vs"), ("fragment", "ps")];

const SHADER_DIGEST_FILE: &str = "shaders.sha256";

fn shader_object_name(module: &str, file_suffix: &str) -> String {
    format!("{module}_{file_suffix}.cso")
}

/// Builds that target Windows embed precompiled HLSL shaders.
///
/// On Windows they are compiled with `fxc.exe`. Other hosts (e.g. cross-compiling
/// with `cargo-xwin`) have no `fxc.exe`, so set `GPUI_SHADERS_DIR` to a directory
/// containing the `.cso` files (and optional `shaders.sha256` digest) from
/// `gpui_renderer_d3d11`'s `OUT_DIR` in a Windows build with the same HLSL sources.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/shaders.hlsl");
    println!("cargo:rerun-if-env-changed=GPUI_FXC_PATH");
    println!("cargo:rerun-if-env-changed=GPUI_SHADERS_DIR");

    let targets_windows = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    if !targets_windows {
        return;
    }
    let debug_assertions = env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let shader_path =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("src/shaders.hlsl");
    let expected_digest = compute_shader_digest(&shader_path);

    if let Some(shaders_dir) = env::var_os("GPUI_SHADERS_DIR") {
        copy_precompiled_shaders(Path::new(&shaders_dir), &out_dir, &expected_digest);
    } else {
        #[cfg(windows)]
        {
            shader_compilation::compile_shaders(&shader_path, &out_dir, debug_assertions);
            let digest_path = out_dir.join(SHADER_DIGEST_FILE);
            fs::write(&digest_path, format!("{expected_digest}\n"))
                .unwrap_or_else(|e| panic!("Failed to write {}: {e}", digest_path.display()));
        }

        #[cfg(not(windows))]
        if debug_assertions {
            write_placeholder_shaders(&out_dir);
        } else {
            panic!(
                "Release builds for Windows compile shaders with fxc.exe, which only runs on Windows. \
                 Set GPUI_SHADERS_DIR to a directory containing the .cso files (matching shader digest \
                 {expected_digest}) from gpui_renderer_d3d11's OUT_DIR in a Windows build."
            );
        }
    }
}

fn copy_precompiled_shaders(shaders_dir: &Path, out_dir: &Path, expected_digest: &str) {
    println!("cargo:rerun-if-changed={}", shaders_dir.display());
    let digest_path = shaders_dir.join(SHADER_DIGEST_FILE);
    if digest_path.is_file() {
        let actual = fs::read_to_string(&digest_path)
            .unwrap_or_else(|e| panic!("Failed to read {}: {e}", digest_path.display()));
        let actual = actual.trim();
        assert_eq!(
            actual,
            expected_digest,
            "Precompiled D3D11 shaders in {} are stale (expected digest {expected_digest}, found {actual}). \
             Update GPUI_SHADERS_DIR to release shaders-d3d11-{}",
            shaders_dir.display(),
            &expected_digest[..12],
        );
    }
    for module in SHADER_MODULES {
        for (_, file_suffix) in SHADER_STAGES {
            let name = shader_object_name(module, file_suffix);
            let source = shaders_dir.join(&name);
            fs::copy(&source, out_dir.join(&name)).unwrap_or_else(|e| {
                panic!(
                    "Failed to copy {} from GPUI_SHADERS_DIR: {e}",
                    source.display()
                )
            });
        }
    }
}

/// Computes a line-ending-independent SHA-256 hex digest of `shaders.hlsl` so
/// precompiled `.cso` archives are verified against the exact HLSL source.
fn compute_shader_digest(shader_path: &Path) -> String {
    let bytes = fs::read(shader_path)
        .unwrap_or_else(|e| panic!("Failed to read {}: {e}", shader_path.display()));
    let normalized: Vec<u8> = bytes.into_iter().filter(|&b| b != b'\r').collect();
    sha256_hex(&normalized)
}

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

/// Lets debug builds for Windows (e.g. `cargo check`) succeed on hosts without `fxc.exe`.
/// The resulting binary cannot create a D3D11 renderer.
#[cfg(not(windows))]
fn write_placeholder_shaders(out_dir: &Path) {
    for module in SHADER_MODULES {
        for (_, file_suffix) in SHADER_STAGES {
            let path = out_dir.join(shader_object_name(module, file_suffix));
            fs::write(&path, [])
                .unwrap_or_else(|e| panic!("Failed to write {}: {e}", path.display()));
        }
    }
}

#[cfg(windows)]
mod shader_compilation {
    use std::{
        path::{Path, PathBuf},
        process::{self, Command},
    };

    pub(super) fn compile_shaders(shader_path: &Path, out_dir: &Path, debug_assertions: bool) {
        let fxc_path = find_fxc_compiler();

        let optimization_flags: &[&str] = if debug_assertions {
            &["/Od", "/Zi"]
        } else {
            &["/O3"]
        };

        for module in super::SHADER_MODULES {
            for (entry_point_suffix, file_suffix) in super::SHADER_STAGES {
                let entry_point = format!("{module}_{entry_point_suffix}");
                let profile = format!("{file_suffix}_4_1");
                let output_path = out_dir.join(super::shader_object_name(module, file_suffix));
                let output = Command::new(&fxc_path)
                    .args(["/nologo", "/T", &profile, "/E", &entry_point, "/Fo"])
                    .arg(&output_path)
                    .args(optimization_flags)
                    .arg(&shader_path)
                    .output();

                match output {
                    Ok(result) if result.status.success() => {}
                    Ok(result) => {
                        println!(
                            "cargo::error=Shader compilation failed for {entry_point}:\n{}",
                            String::from_utf8_lossy(&result.stderr)
                        );
                        process::exit(1);
                    }
                    Err(e) => {
                        println!("cargo::error=Failed to run fxc for {entry_point}: {e}");
                        process::exit(1);
                    }
                }
            }
        }
    }

    /// You can set the `GPUI_FXC_PATH` environment variable to specify the path to the fxc.exe compiler.
    fn find_fxc_compiler() -> PathBuf {
        if let Ok(path) = std::env::var("GPUI_FXC_PATH")
            && Path::new(&path).exists()
        {
            return PathBuf::from(path);
        }

        let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
        let sdk = find_msvc_tools::find_windows_sdk(&target_arch)
            .unwrap_or_else(|| panic!("Failed to find the Windows SDK"));
        sdk.path()
            .map(|directory| directory.join("fxc.exe"))
            .find(|path| path.is_file())
            .unwrap_or_else(|| {
                panic!(
                    "Failed to find fxc.exe in Windows SDK {}. Set GPUI_FXC_PATH to its location.",
                    sdk.sdk_version()
                )
            })
    }
}
