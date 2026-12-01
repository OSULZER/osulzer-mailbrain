//! fastembed provider: `multilingual-e5-small` (384 dimensions) on the CPU via ONNX Runtime.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use mailbrain_core::index::embed::{EmbedError, Embedder, EmbedderProvider};

const MODEL_ID: &str = "multilingual-e5-small";
const DIM: usize = 384;
/// Small batches keep the memory peak low: every text in a batch is padded to the longest one
/// in it (at most 512 tokens), so the activations grow with batch size times that length.
const BATCH_SIZE: usize = 8;
/// Folder name the Hugging Face cache uses for the model repository.
const REPO_DIR: &str = "models--intfloat--multilingual-e5-small";

pub struct FastembedProvider {
    model_dir: PathBuf,
    /// Threads the next `load` gives ONNX Runtime; at least 1.
    threads: AtomicU32,
}

impl FastembedProvider {
    /// `model_dir` is where the model files are cached (and downloaded to); `threads` is the
    /// user's setting. The process environment (`HF_HOME`, `TOKENIZERS_PARALLELISM`) is the
    /// app's business: it is set once at startup, before any thread exists.
    pub fn new(model_dir: PathBuf, threads: u32) -> Self {
        FastembedProvider {
            model_dir,
            threads: AtomicU32::new(threads.max(1)),
        }
    }
}

fn has_model_file(model_dir: &Path) -> bool {
    let Ok(snapshots) = std::fs::read_dir(model_dir.join(REPO_DIR).join("snapshots")) else {
        return false;
    };
    snapshots
        .flatten()
        .any(|s| s.path().join("onnx").join("model.onnx").is_file())
}

struct FastembedEmbedder {
    model: TextEmbedding,
}

/// Runs `run` on consecutive slices of at most `max` texts and concatenates the results in
/// order, so one inference call never holds more than `max` padded sequences in memory.
fn embed_in_calls<F>(texts: &[String], max: usize, mut run: F) -> Result<Vec<Vec<f32>>, EmbedError>
where
    F: FnMut(&[String]) -> Result<Vec<Vec<f32>>, EmbedError>,
{
    let mut out = Vec::with_capacity(texts.len());
    for chunk in texts.chunks(max.max(1)) {
        out.extend(run(chunk)?);
    }
    Ok(out)
}

impl Embedder for FastembedEmbedder {
    fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        embed_in_calls(texts, BATCH_SIZE, |chunk| {
            self.model
                .embed(chunk, Some(BATCH_SIZE))
                .map_err(|_| EmbedError::Failed("model inference failed".into()))
        })
    }
}

impl EmbedderProvider for FastembedProvider {
    fn model_id(&self) -> &str {
        MODEL_ID
    }

    fn dim(&self) -> usize {
        DIM
    }

    fn is_cached(&self) -> bool {
        has_model_file(&self.model_dir)
    }

    /// Calibrated on one sample pair (relevant 0.126, unrelated 0.231 cosine distance for
    /// multilingual-e5-small); re-calibrate with real mail.
    fn max_distance(&self) -> f32 {
        0.20
    }

    /// Measured on-disk size of the cached `multilingual-e5-small` model folder.
    fn expected_bytes(&self) -> u64 {
        487_352_545
    }

    fn threads(&self) -> u32 {
        self.threads.load(Ordering::SeqCst)
    }

    fn set_threads(&self, n: u32) {
        self.threads.store(n.max(1), Ordering::SeqCst);
    }

    /// Blocking; downloads the model when it is not cached.
    fn load(&self) -> Result<Box<dyn Embedder>, EmbedError> {
        // Without spinning, idle pool threads sleep instead of busy-waiting on the cores.
        let options = TextInitOptions::new(EmbeddingModel::MultilingualE5Small)
            .with_cache_dir(self.model_dir.clone())
            .with_show_download_progress(false)
            .with_intra_threads(self.threads() as usize)
            // ONNX Runtime's default CPU provider (arena on). An explicit arena-off provider was
            // in place when the app crashed twice with heap corruption (2026-11-22/23), so it
            // is not set until that crash is understood.
            .with_session_config("session.intra_op.allow_spinning", "0")
            .with_session_config("session.inter_op.allow_spinning", "0");
        // The crate's error text can name paths of the user profile: keep only the fact.
        let model = TextEmbedding::try_new(options).map_err(|_| {
            EmbedError::Unavailable(if self.is_cached() {
                "model files could not be loaded".into()
            } else {
                "model could not be downloaded or loaded".into()
            })
        })?;
        Ok(Box::new(FastembedEmbedder { model }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_cached_is_false_for_an_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        let p = FastembedProvider::new(dir.path().to_path_buf(), 1);
        assert!(!p.is_cached());
        assert_eq!((p.model_id(), p.dim()), ("multilingual-e5-small", 384));
    }

    #[test]
    fn is_cached_finds_the_onnx_file_in_a_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let p = FastembedProvider::new(dir.path().to_path_buf(), 1);
        let onnx = dir
            .path()
            .join(REPO_DIR)
            .join("snapshots")
            .join("abc")
            .join("onnx");
        std::fs::create_dir_all(&onnx).unwrap();
        assert!(!p.is_cached());
        std::fs::write(onnx.join("model.onnx"), b"x").unwrap();
        assert!(p.is_cached());
    }

    #[test]
    fn batch_size_is_eight() {
        assert_eq!(BATCH_SIZE, 8);
    }

    #[test]
    fn embed_in_calls_uses_at_most_max_per_call_and_keeps_order() {
        let texts: Vec<String> = (0..20).map(|i| i.to_string()).collect();
        let mut sizes = Vec::new();
        let out = embed_in_calls(&texts, BATCH_SIZE, |c| {
            sizes.push(c.len());
            Ok(c.iter().map(|t| vec![t.parse::<f32>().unwrap()]).collect())
        })
        .unwrap();
        assert_eq!(sizes, vec![8, 8, 4]);
        let got: Vec<f32> = out.into_iter().map(|v| v[0]).collect();
        assert_eq!(got, (0..20).map(|i| i as f32).collect::<Vec<_>>());
    }

    fn dot(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    /// Downloads ~490 MB (or reuses `target/test-models`). Run with `--ignored`.
    #[test]
    #[ignore]
    fn real_model_embeds_german_text() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-models");
        // HF_HOME would redirect the files; the app removes it at startup, so do the same.
        let elsewhere = tempfile::tempdir().unwrap();
        std::env::remove_var("HF_HOME");
        let p = FastembedProvider::new(dir.clone(), 2);
        let t = std::time::Instant::now();
        let mut m = p.load().expect("model loads");
        println!("load (incl. download if needed): {:?}", t.elapsed());
        assert!(p.is_cached());
        assert!(!elsewhere.path().join(REPO_DIR).exists());
        let v = m
            .embed(&[
                "query: Rechnung vom März".to_string(),
                "passage: Die Rechnung vom März über 120 Euro ist am Freitag fällig.".to_string(),
                "passage: Das Fußballspiel am Samstag endete mit einem 2:1 für den Heimverein."
                    .to_string(),
            ])
            .unwrap();
        assert_eq!(v.len(), 3);
        for x in &v {
            assert_eq!(x.len(), 384);
            let norm = dot(x, x).sqrt();
            assert!((norm - 1.0).abs() < 1e-3, "norm {norm}");
        }
        assert!(dot(&v[0], &v[1]) > dot(&v[0], &v[2]));
    }

    #[test]
    fn fastembed_provider_uses_the_set_thread_count() {
        let p = FastembedProvider::new(PathBuf::from("unused"), 2);
        assert_eq!(p.expected_bytes(), 487_352_545);
        assert_eq!(p.threads(), 2);
        p.set_threads(3);
        assert_eq!(p.threads(), 3);
        p.set_threads(0);
        assert_eq!(p.threads(), 1);
    }
}
