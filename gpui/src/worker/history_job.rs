use super::*;
use translate::Translator;

pub(super) fn run(cfg: &Value, proto: &Arc<Protocol>) -> Result<(), String> {
    let root = Path::new(cfg["root"].as_str().ok_or("Missing data directory")?);
    let backend = cfg["backend"].as_str().ok_or("Missing backend")?;
    let language = cfg["language"].as_str().ok_or("Missing language")?;
    let source = cfg["source"].as_str().unwrap_or("auto");
    let (model, server) = runtime_assets::install_translation(
        root,
        backend,
        None,
        false,
        &AtomicBool::new(false),
        &|_| {},
    )?;
    let out = proto.clone();
    let mut translator = LlamaTranslator::start(
        &LlamaConfig {
            llama_server: server.to_string_lossy().into_owned(),
            translation_model: model.to_string_lossy().into_owned(),
            translation_model_type: "hunyuan_v1_dense".into(),
            gpu: if backend == "cpu" { -1 } else { 0 },
            translation_threads: 2,
            llama_device: None,
        },
        Arc::new(move |index, _, _, text, done| {
            if done {
                out.emit(json!({"type":"translated","index":index,"text":text}));
            }
        }),
    )?;
    for cue in cfg["segments"].as_array().ok_or("Missing segments")? {
        let index = cue["index"].as_u64().ok_or("Missing index")?;
        translator.translate(
            cue["text"].as_str().ok_or("Missing text")?,
            language,
            source,
            index,
            &index.to_string(),
        )?;
    }
    Ok(())
}
