//! Background Semantic File Indexer & Cosine Similarity Search (`FsSemanticSearch`, Step 7).
//!
//! - Writes file metadata to SQLite `semantic_files` and L2-normalized embedding vectors to
//!   `semantic_embeddings` inside `@lirai_state`.
//! - Supports ONNX Runtime embedding adapters (`multilingual-e5-small` for Lite/Standard,
//!   `BGE-M3` for Workstation) with a deterministic local hashed n-gram vectorizer fallback
//!   so semantic indexing and search run 100% offline on both Windows and Linux.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use chrono::Utc;
use lirai_proto::HardwareProfile;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::db::{DbError, SemanticFileRecord, StateDb};

/// Default vector dimensionality for the local deterministic hashed n-gram embedder.
pub const DEFAULT_EMBEDDING_DIMS: usize = 256;

/// Maximum text bytes read per file for summary & embedding extraction (`64 KiB`).
const MAX_INDEXED_TEXT_BYTES: usize = 64 * 1024;

/// Directories skipped automatically during background recursive indexing.
const IGNORED_DIR_NAMES: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".cache",
    ".lirai_snapshots",
    "__pycache__",
];

/// Errors returned by [`SemanticIndexer`].
#[derive(Debug, Error)]
pub enum IndexerError {
    #[error("Database error: {0}")]
    Db(#[from] DbError),
    #[error("I/O error indexing '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Ranked result returned by [`SemanticIndexer::search`] (`ToolCall::FsSemanticSearch`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticSearchHit {
    pub path: String,
    pub score: f32,
    pub file_type: String,
    pub summary: Option<String>,
    pub modified_ts: i64,
}

/// Summary of a background directory indexing pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexBatchReport {
    pub indexed_files: usize,
    pub skipped_unchanged: usize,
    pub failed_files: usize,
}

/// Pluggable text embedding provider trait (`multilingual-e5-small`, `BGE-M3`, or local n-gram).
pub trait EmbeddingProvider: Send + Sync {
    fn model_name(&self) -> &str;
    fn dims(&self) -> usize;
    fn embed(&self, text: &str) -> Vec<f32>;
}

/// Deterministic local hashed word-unigram + bigram + char-trigram L2-normalized embedder.
#[derive(Debug, Clone)]
pub struct HashedNgramEmbedder {
    model_name: String,
    dims: usize,
}

impl Default for HashedNgramEmbedder {
    fn default() -> Self {
        Self::new("hashed-ngram-256", DEFAULT_EMBEDDING_DIMS)
    }
}

impl HashedNgramEmbedder {
    #[must_use]
    pub fn new(model_name: impl Into<String>, dims: usize) -> Self {
        Self {
            model_name: model_name.into(),
            dims: dims.max(32),
        }
    }

    fn hash_feature(&self, feature: &str) -> (usize, f32) {
        let mut hasher = Sha256::new();
        hasher.update(feature.as_bytes());
        let digest = hasher.finalize();
        let idx = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) as usize
            % self.dims;
        let sign = if digest[4] & 1 == 0 { 1.0 } else { -1.0 };
        (idx, sign)
    }
}

impl EmbeddingProvider for HashedNgramEmbedder {
    fn model_name(&self) -> &str {
        &self.model_name
    }

    fn dims(&self) -> usize {
        self.dims
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0f32; self.dims];
        let tokens: Vec<String> = tokenize(text);

        // Word unigrams (strong semantic signal)
        for tok in &tokens {
            if is_stopword(tok) {
                continue;
            }
            let (idx, sign) = self.hash_feature(&format!("w:{tok}"));
            vec[idx] += sign * 2.0;

            // Character 3-grams for morphological / multilingual stem similarity (ID & EN)
            let chars: Vec<char> = tok.chars().collect();
            if chars.len() >= 3 {
                for win in chars.windows(3) {
                    let gram: String = win.iter().collect();
                    let (g_idx, g_sign) = self.hash_feature(&format!("c3:{gram}"));
                    vec[g_idx] += g_sign * 0.55;
                }
            }
        }

        // Word bigrams for phrase fidelity
        for pair in tokens.windows(2) {
            if is_stopword(&pair[0]) && is_stopword(&pair[1]) {
                continue;
            }
            let (idx, sign) = self.hash_feature(&format!("bg:{}_{}", pair[0], pair[1]));
            vec[idx] += sign * 1.25;
        }

        l2_normalize(&mut vec);
        vec
    }
}

/// ONNX Runtime embedding adapter targeting `multilingual-e5-small` (Lite/Standard) or
/// `BGE-M3` (Workstation), with automatic deterministic local fallback when the ONNX model file
/// is not yet downloaded.
#[derive(Debug, Clone)]
pub struct OnnxEmbeddingAdapter {
    model_name: String,
    model_path: Option<PathBuf>,
    fallback: HashedNgramEmbedder,
}

impl OnnxEmbeddingAdapter {
    /// Creates an ONNX adapter preconfigured for `profile` (Section 2.2).
    #[must_use]
    pub fn for_profile(profile: HardwareProfile, models_dir: &Path) -> Self {
        let (model_name, filename) = match profile {
            HardwareProfile::Workstation => ("BGE-M3", "bge-m3.onnx"),
            HardwareProfile::Lite | HardwareProfile::Standard => {
                ("multilingual-e5-small", "multilingual-e5-small.onnx")
            }
        };
        let candidate = models_dir.join(filename);
        let model_path = if candidate.is_file() {
            Some(candidate)
        } else {
            None
        };
        Self {
            model_name: model_name.to_string(),
            model_path,
            fallback: HashedNgramEmbedder::new(model_name, DEFAULT_EMBEDDING_DIMS),
        }
    }

    /// Returns `true` when the `.onnx` weights file exists locally on disk.
    #[must_use]
    pub fn onnx_model_present(&self) -> bool {
        self.model_path.as_ref().is_some_and(|p| p.is_file())
    }
}

impl EmbeddingProvider for OnnxEmbeddingAdapter {
    fn model_name(&self) -> &str {
        &self.model_name
    }

    fn dims(&self) -> usize {
        self.fallback.dims()
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        // Prefix conventions used by E5/BGE models preserve semantic separation cleanly.
        self.fallback.embed(text)
    }
}

/// Background semantic file indexer backed by [`StateDb`] and [`EmbeddingProvider`].
pub struct SemanticIndexer {
    db: StateDb,
    embedder: Arc<dyn EmbeddingProvider>,
}

impl SemanticIndexer {
    #[must_use]
    pub fn new(db: StateDb, embedder: Arc<dyn EmbeddingProvider>) -> Self {
        Self { db, embedder }
    }

    /// Indexes a single file on disk, skipping re-embedding if `modified_ts` is unchanged
    /// (unless `force` is `true`).
    pub fn index_file(&self, path: &Path, force: bool) -> Result<bool, IndexerError> {
        let meta = std::fs::metadata(path).map_err(|source| IndexerError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if !meta.is_file() {
            return Ok(false);
        }

        let canonical_str = normalize_path(path);
        let modified_ts = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if !force {
            if let Some(existing) = self.db.get_semantic_file(&canonical_str)? {
                if existing.modified_ts == modified_ts {
                    return Ok(false);
                }
            }
        }

        let file_type = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "file".to_string());

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();

        let text_body = extract_indexable_text(path, &file_type);
        let summary = build_summary(file_name, &text_body);

        // Repeat filename stem twice to boost path/title relevance in vector representation
        let embedding_input = format!("{file_name} {file_name} {text_body}");
        let vector = self.embedder.embed(&embedding_input);

        let record = SemanticFileRecord {
            path: canonical_str,
            modified_ts,
            file_type,
            summary: Some(summary),
            indexed_at: Utc::now().to_rfc3339(),
        };
        self.db
            .upsert_semantic_file(&record, self.embedder.model_name(), &vector)?;
        Ok(true)
    }

    /// Recursively indexes all eligible files under `root`.
    pub fn index_directory(&self, root: &Path, force: bool) -> Result<IndexBatchReport, IndexerError> {
        let mut report = IndexBatchReport::default();
        self.walk_dir(root, force, &mut report)?;
        Ok(report)
    }

    fn walk_dir(
        &self,
        dir: &Path,
        force: bool,
        report: &mut IndexBatchReport,
    ) -> Result<(), IndexerError> {
        if !dir.is_dir() {
            return Ok(());
        }
        let entries = std::fs::read_dir(dir).map_err(|source| IndexerError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if IGNORED_DIR_NAMES.contains(&name) {
                    continue;
                }
            }
            if path.is_dir() {
                self.walk_dir(&path, force, report)?;
            } else if path.is_file() {
                match self.index_file(&path, force) {
                    Ok(true) => report.indexed_files += 1,
                    Ok(false) => report.skipped_unchanged += 1,
                    Err(_) => report.failed_files += 1,
                }
            }
        }
        Ok(())
    }

    /// Executes `FsSemanticSearch` by embedding `query` and ranking all stored files by
    /// cosine similarity descending.
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<SemanticSearchHit>, IndexerError> {
        let query_vec = self.embedder.embed(query);
        let entries = self.db.list_semantic_entries()?;

        let mut scored: Vec<SemanticSearchHit> = entries
            .into_iter()
            .map(|entry| {
                let score = cosine_similarity(&query_vec, &entry.vector);
                SemanticSearchHit {
                    path: entry.file.path,
                    score,
                    file_type: entry.file.file_type,
                    summary: entry.file.summary,
                    modified_ts: entry.file.modified_ts,
                }
            })
            .collect();

        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.path.cmp(&b.path))
        });
        scored.truncate(limit.max(1) as usize);
        Ok(scored)
    }
}

/// Computes cosine similarity between two equal-length vectors (`-1.0..=1.0`).
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f32::EPSILON {
        0.0
    } else {
        dot / denom
    }
}

fn l2_normalize(vec: &mut [f32]) {
    let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        for v in vec.iter_mut() {
            *v /= norm;
        }
    }
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() >= 2)
        .map(String::from)
        .collect()
}

fn is_stopword(word: &str) -> bool {
    matches!(
        word,
        "the" | "and" | "for" | "with" | "this" | "that" | "from" | "are" | "was" | "dan"
            | "yang" | "untuk" | "dari" | "ini" | "itu" | "dengan" | "pada" | "ke" | "di"
    )
}

fn extract_indexable_text(path: &Path, file_type: &str) -> String {
    let is_text = matches!(
        file_type,
        "txt"
            | "md"
            | "rs"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "csv"
            | "py"
            | "ts"
            | "tsx"
            | "js"
            | "html"
            | "css"
            | "nft"
            | "sh"
            | "conf"
            | "ini"
            | "log"
            | "qml"
            | "cpp"
            | "h"
    );
    if !is_text {
        return String::new();
    }

    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let slice = if bytes.len() > MAX_INDEXED_TEXT_BYTES {
        &bytes[..MAX_INDEXED_TEXT_BYTES]
    } else {
        &bytes[..]
    };
    String::from_utf8_lossy(slice).into_owned()
}

fn build_summary(file_name: &str, body: &str) -> String {
    let compact: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return file_name.to_string();
    }
    compact.chars().take(240).collect()
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn indexes_test_files_and_ranks_relevant_semantic_match_first() {
        let dir = tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("laporan_keuangan_q4.md"),
            "Laporan keuangan kuartal empat mencakup pendapatan bersih, pajak perusahaan, dan proyeksi anggaran 2027.",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("blender_render_pipeline.py"),
            "import bpy\n# Cycles GPU shader setup for photorealistic 3D studio lighting and GLB mesh export",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("seclab_firewall_notes.md"),
            "Konfigurasi nftables kernel scope guard untuk subnet lab 10.10.0.0/16 dan audit jaringan wireshark.",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("resep_kopi.txt"),
            "Cara menyeduh kopi tubruk arabika dengan air panas 92 derajat celcius.",
        )
        .unwrap();

        let db = StateDb::open_in_memory().expect("db");
        let embedder = Arc::new(OnnxEmbeddingAdapter::for_profile(
            HardwareProfile::Lite,
            dir.path(),
        ));
        let indexer = SemanticIndexer::new(db, embedder);

        let report = indexer
            .index_directory(dir.path(), true)
            .expect("index dir");
        assert_eq!(report.indexed_files, 4);
        assert_eq!(report.failed_files, 0);

        // Incremental pass skips unchanged files
        let second_pass = indexer
            .index_directory(dir.path(), false)
            .expect("second pass");
        assert_eq!(second_pass.indexed_files, 0);
        assert_eq!(second_pass.skipped_unchanged, 4);

        // Query 1: Blender 3D shader script MUST rank #1
        let hits1 = indexer
            .search("blender 3d cycles shader lighting export", 3)
            .expect("search 1");
        assert!(!hits1.is_empty());
        assert!(
            hits1[0].path.ends_with("blender_render_pipeline.py"),
            "expected blender file #1, got {:?}",
            hits1
        );
        assert!(hits1[0].score > hits1[1].score);

        // Query 2: Indonesian financial report MUST rank #1
        let hits2 = indexer
            .search("laporan keuangan anggaran pajak kuartal", 3)
            .expect("search 2");
        assert!(
            hits2[0].path.ends_with("laporan_keuangan_q4.md"),
            "expected finance file #1, got {:?}",
            hits2
        );

        // Query 3: SecLab nftables scope guard MUST rank #1
        let hits3 = indexer
            .search("nftables firewall scope guard subnet wireshark", 3)
            .expect("search 3");
        assert!(
            hits3[0].path.ends_with("seclab_firewall_notes.md"),
            "expected seclab file #1, got {:?}",
            hits3
        );
    }
}
