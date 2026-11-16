use std::{env, fs, path::PathBuf};
use windows::{
    Win32::Graphics::Direct3D::{Fxc::*, ID3DBlob},
    core::*,
};

const SHADER: &str = "shaders/glass.hlsl";

fn blob_bytes(blob: &ID3DBlob) -> Vec<u8> {
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
            .to_vec()
    }
}

fn compile(source: &[u8], entry: PCSTR, target: PCSTR) -> Vec<u8> {
    let mut code = None;
    let mut errors = None;
    let result = unsafe {
        D3DCompile(
            source.as_ptr() as _,
            source.len(),
            s!("glass.hlsl"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    let messages = errors
        .as_ref()
        .map(|b| String::from_utf8_lossy(&blob_bytes(b)).into_owned());
    if result.is_err() {
        panic!(
            "{SHADER} failed to compile:\n{}",
            messages.unwrap_or_default()
        );
    }
    for line in messages.unwrap_or_default().lines() {
        println!("cargo:warning={line}");
    }
    blob_bytes(&code.expect("D3DCompile returned no bytecode"))
}

fn main() {
    println!("cargo:rerun-if-changed={SHADER}");
    let source = fs::read(SHADER).expect("read shader source");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(
        out.join("glass_vs.cso"),
        compile(&source, s!("vs_main"), s!("vs_4_0")),
    )
    .unwrap();
    fs::write(
        out.join("glass_ps.cso"),
        compile(&source, s!("ps_main"), s!("ps_4_0")),
    )
    .unwrap();
}
