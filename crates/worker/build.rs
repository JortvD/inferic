use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=INFERIC_VLLM_RS");
    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR")).join("vllm-rs");
    if let Some(binary) = env::var_os("INFERIC_VLLM_RS") {
        println!(
            "cargo:rerun-if-changed={}",
            PathBuf::from(&binary).display()
        );
        fs::copy(binary, output).expect("copy the patched Linux AMD64 vLLM frontend");
    } else {
        // Host-side Cargo tests do not launch the Linux inference runtime.
        fs::write(output, []).expect("write the empty frontend fixture");
    }
}
