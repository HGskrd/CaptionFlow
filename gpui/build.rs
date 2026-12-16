fn main() {
    generate_catalog();
    println!("cargo:rerun-if-changed=../portable/resources/CaptionFlow.ico");
    println!("cargo:rerun-if-changed=windows.manifest");
    #[cfg(windows)]
    {
        winresource::WindowsResource::new()
            .set_manifest_file("windows.manifest")
            .set_icon("../portable/resources/CaptionFlow.ico")
            .set("ProductName", "CaptionFlow")
            .set("FileDescription", "CaptionFlow")
            .compile()
            .expect("embed the CaptionFlow icon");
    }
}

fn generate_catalog() {
    use std::{fmt::Write, fs, path::PathBuf};
    let root = PathBuf::from("../Sources/CaptionFlow/Resources/worker");
    let read = |name: &str| -> serde_json::Value {
        let path = root.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };
    assert_eq!(read("release.json")["version"], env!("CARGO_PKG_VERSION"));
    let catalog = read("catalog.json");
    let mut code = String::new();
    for field in ["nemo_version", "llama_tag", "cohere_version"] {
        writeln!(
            code,
            "pub const {}:&str={:?};",
            field.to_uppercase(),
            catalog[field].as_str().unwrap()
        )
        .unwrap();
    }
    for (id, m) in catalog["models"].as_object().unwrap() {
        let name = match id.as_str() {
            "nemotron" => "NEMOTRON_MODEL",
            "hy-mt2" => "HY_MT2_MODEL",
            "diarization" => "DIAR_MODEL",
            "cohere-nano" => "COHERE_NANO",
            "cohere-full" => "COHERE_FULL",
            _ => panic!("Unknown model {id}"),
        };
        if let Some(alias) = m["alias"].as_str() {
            writeln!(code, "pub const {name}_ALIAS:&str={alias:?};").unwrap();
        }
        writeln!(code, "pub const {name}:ModelSpec=ModelSpec{{").unwrap();
        for field in ["repo", "revision", "file", "sha256"] {
            let value = m[field].as_str().unwrap();
            if field == "sha256" || field == "revision" {
                assert_eq!(value.len(), if field == "sha256" { 64 } else { 40 });
                assert!(value.bytes().all(|c| c.is_ascii_hexdigit()));
            }
            writeln!(code, "{field}:{value:?},").unwrap();
        }
        code.push_str("};\n");
    }
    for (field, name) in [
        ("nemo_hashes", "nemo_hash"),
        ("llama_assets", "llama_asset"),
        ("cohere_runtimes", "cohere_runtime"),
    ] {
        let pair = name != "nemo_hash";
        let ty = if pair {
            "(&'static str,&'static str)"
        } else {
            "&'static str"
        };
        writeln!(code, "pub fn {name}(key:&str)->Option<{ty}>{{match key{{").unwrap();
        for (k, v) in catalog[field].as_object().unwrap() {
            let hash = if pair { &v[1] } else { v }.as_str().unwrap();
            assert!(hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()));
            let entry = if pair {
                format!("({:?},{hash:?})", v[0].as_str().unwrap())
            } else {
                format!("{hash:?}")
            };
            writeln!(code, "{k:?}=>Some({entry}),").unwrap();
        }
        code.push_str("_=>None}}\n");
    }
    code.push_str("pub const COHERE_LANGUAGES:&[(&str,&str)]=&[");
    for (name, value) in catalog["cohere_languages"].as_object().unwrap() {
        writeln!(code, "({name:?},{:?}),", value.as_str().unwrap()).unwrap();
    }
    code.push_str("];\n");
    fs::write(
        PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("catalog.rs"),
        code,
    )
    .unwrap();
}
