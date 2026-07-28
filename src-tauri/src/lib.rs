use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::{DateTime, Local};
use exif::{In, Tag};
use image::{imageops::FilterType, DynamicImage, ImageFormat};
use reqwest::blocking::Client;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufReader, Cursor, Read},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;
use walkdir::WalkDir;

const DEFAULT_CATEGORIES: [&str; 11] = [
    "人物", "宠物", "风景", "建筑", "食物", "商品", "文档", "截图", "交通", "植物", "其他",
];

#[derive(Default)]
struct AppState {
    db_path: PathBuf,
    roots: Mutex<Vec<PathBuf>>,
    cancelled: Mutex<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalysisResult {
    title: String,
    suggested_filename: String,
    category: String,
    tags: Vec<String>,
    visible_text: String,
    summary: String,
    theme: String,
    scene: String,
    style: String,
    confidence: f64,
    collection: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageRecord {
    path: String,
    name: String,
    extension: String,
    size_bytes: u64,
    width: u32,
    height: u32,
    modified_at: String,
    sha256: String,
    perceptual_hash: String,
    analysis: Option<AnalysisResult>,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrganizePlanItem {
    source: String,
    target: String,
    selected: bool,
    category: String,
    resolution_bucket: String,
    collection: String,
    filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateMatch {
    left: ImageRecord,
    right: ImageRecord,
    similarity: f64,
    exact: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationItem {
    source: String,
    target: String,
    moved: bool,
    undo_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchOperation {
    id: String,
    created_at: String,
    items: Vec<OperationItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    ollama_url: String,
    model: String,
    categories: Vec<String>,
    analysis_max_side: u32,
    duplicate_threshold: f64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            ollama_url: "http://127.0.0.1:11434".into(),
            model: "qwen2.5vl:3b".into(),
            categories: DEFAULT_CATEGORIES.iter().map(|value| value.to_string()).collect(),
            analysis_max_side: 800,
            duplicate_threshold: 90.0,
        }
    }
}

#[derive(Serialize)]
struct AnalysisProgress {
    current: usize,
    total: usize,
    file: String,
    status: String,
}

fn app_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn open_db(path: &Path) -> Result<Connection, String> {
    Connection::open(path).map_err(app_error)
}

fn init_db(path: &Path) -> Result<(), String> {
    let connection = open_db(path)?;
    connection
        .execute_batch(
            "
            CREATE TABLE IF NOT EXISTS settings (
              key TEXT PRIMARY KEY,
              value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS analysis_cache (
              content_hash TEXT NOT NULL,
              model TEXT NOT NULL,
              max_side INTEGER NOT NULL,
              result_json TEXT NOT NULL,
              created_at TEXT NOT NULL,
              PRIMARY KEY (content_hash, model, max_side)
            );
            CREATE TABLE IF NOT EXISTS operations (
              id TEXT PRIMARY KEY,
              created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS operation_items (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              batch_id TEXT NOT NULL,
              source TEXT NOT NULL,
              target TEXT NOT NULL,
              undone INTEGER NOT NULL DEFAULT 0,
              undo_error TEXT,
              FOREIGN KEY(batch_id) REFERENCES operations(id)
            );
            ",
        )
        .map_err(app_error)
}

fn is_image(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()).map(|value| value.to_ascii_lowercase()),
        Some(value) if ["jpg", "jpeg", "png", "webp", "bmp", "gif"].contains(&value.as_str())
    )
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(app_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 64];
    loop {
        let count = file.read(&mut buffer).map_err(app_error)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn dhash_file(path: &Path) -> Result<String, String> {
    let image = image::open(path).map_err(app_error)?;
    let gray = image.resize_exact(9, 8, FilterType::Triangle).grayscale().to_luma8();
    let mut hash = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            let left = gray.get_pixel(x, y)[0];
            let right = gray.get_pixel(x + 1, y)[0];
            if left > right {
                hash |= 1 << (y * 8 + x);
            }
        }
    }
    Ok(format!("{hash:016x}"))
}

fn local_time(time: std::time::SystemTime) -> String {
    DateTime::<Local>::from(time).to_rfc3339()
}

fn scan_image(path: &Path) -> Result<ImageRecord, String> {
    let metadata = fs::metadata(path).map_err(app_error)?;
    let (width, height) = image::image_dimensions(path).map_err(app_error)?;
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or_default().to_string();
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    Ok(ImageRecord {
        path: path.to_string_lossy().to_string(),
        name,
        extension,
        size_bytes: metadata.len(),
        width,
        height,
        modified_at: metadata.modified().map(local_time).unwrap_or_default(),
        sha256: sha256_file(path)?,
        perceptual_hash: dhash_file(path).unwrap_or_default(),
        analysis: None,
        error: None,
    })
}

fn scan_directory_impl(root: &Path) -> Result<Vec<ImageRecord>, String> {
    let mut records = Vec::new();
    for entry in WalkDir::new(root).follow_links(false).into_iter().filter_map(Result::ok) {
        let path = entry.path();
        if !entry.file_type().is_file() || !is_image(path) {
            continue;
        }
        match scan_image(path) {
            Ok(record) => records.push(record),
            Err(_) => continue,
        }
    }
    records.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(records)
}

fn authorize_path(state: &AppState, path: &Path) -> Result<(), String> {
    let roots = state.roots.lock().map_err(app_error)?;
    if roots.iter().any(|root| path.starts_with(root)) {
        Ok(())
    } else {
        Err("该目录尚未经用户选择授权。请先使用目录选择器选择它。".into())
    }
}

#[tauri::command]
fn authorize_directory(state: State<AppState>, path: String) -> Result<(), String> {
    let root = PathBuf::from(path).canonicalize().map_err(app_error)?;
    if !root.is_dir() {
        return Err("请选择有效的目录。".into());
    }
    let mut roots = state.roots.lock().map_err(app_error)?;
    if !roots.contains(&root) {
        roots.push(root);
    }
    Ok(())
}

#[tauri::command]
fn scan_directory(state: State<AppState>, path: String) -> Result<Vec<ImageRecord>, String> {
    let root = PathBuf::from(path).canonicalize().map_err(app_error)?;
    authorize_path(&state, &root)?;
    scan_directory_impl(&root)
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> Result<AppSettings, String> {
    let connection = open_db(&state.db_path)?;
    let value: Option<String> = connection
        .query_row("SELECT value FROM settings WHERE key = 'app_settings'", [], |row| row.get(0))
        .optional()
        .map_err(app_error)?;
    value
        .map(|json| serde_json::from_str(&json).map_err(app_error))
        .unwrap_or_else(|| Ok(AppSettings::default()))
}

#[tauri::command]
fn save_settings(state: State<AppState>, settings: AppSettings) -> Result<(), String> {
    let connection = open_db(&state.db_path)?;
    connection
        .execute(
            "INSERT INTO settings(key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [serde_json::to_string(&settings).map_err(app_error)?],
        )
        .map_err(app_error)?;
    Ok(())
}

#[tauri::command]
fn list_ollama_models(ollama_url: String) -> Result<Vec<String>, String> {
    let url = format!("{}/api/tags", ollama_url.trim_end_matches('/'));
    let response: serde_json::Value = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(app_error)?
        .get(url)
        .send()
        .map_err(|_| "无法连接 Ollama。请确认服务正在运行。".to_string())?
        .error_for_status()
        .map_err(app_error)?
        .json()
        .map_err(app_error)?;
    Ok(response["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["name"].as_str())
        .map(str::to_string)
        .collect())
}

fn analysis_schema(categories: &[String]) -> serde_json::Value {
    json!({
      "type": "object",
      "properties": {
        "title": {"type": "string"},
        "suggested_filename": {"type": "string"},
        "category": {"type": "string", "enum": categories},
        "tags": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 8},
        "visible_text": {"type": "string"},
        "summary": {"type": "string"},
        "theme": {"type": "string"},
        "scene": {"type": "string"},
        "style": {"type": "string"},
        "confidence": {"type": "number", "minimum": 0, "maximum": 1}
      },
      "required": ["title", "suggested_filename", "category", "tags", "visible_text", "summary", "theme", "scene", "style", "confidence"],
      "additionalProperties": false
    })
}

fn thumbnail_base64(path: &Path, max_side: u32) -> Result<String, String> {
    let source = image::open(path).map_err(app_error)?;
    let resized = source.thumbnail(max_side.max(1), max_side.max(1)).to_rgb8();
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(resized)
        .write_to(&mut output, ImageFormat::Jpeg)
        .map_err(app_error)?;
    Ok(BASE64.encode(output.into_inner()))
}

fn cached_analysis(state: &AppState, hash: &str, model: &str, max_side: u32) -> Result<Option<AnalysisResult>, String> {
    let connection = open_db(&state.db_path)?;
    let value: Option<String> = connection
        .query_row(
            "SELECT result_json FROM analysis_cache WHERE content_hash = ?1 AND model = ?2 AND max_side = ?3",
            params![hash, model, max_side],
            |row| row.get(0),
        )
        .optional()
        .map_err(app_error)?;
    value.map(|json| serde_json::from_str(&json).map_err(app_error)).transpose()
}

fn save_cached_analysis(state: &AppState, hash: &str, settings: &AppSettings, result: &AnalysisResult) -> Result<(), String> {
    let connection = open_db(&state.db_path)?;
    connection
        .execute(
            "INSERT OR REPLACE INTO analysis_cache(content_hash, model, max_side, result_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                hash,
                settings.model,
                settings.analysis_max_side,
                serde_json::to_string(result).map_err(app_error)?,
                Local::now().to_rfc3339()
            ],
        )
        .map_err(app_error)?;
    Ok(())
}

fn ask_ollama(record: &ImageRecord, settings: &AppSettings) -> Result<AnalysisResult, String> {
    let image = thumbnail_base64(Path::new(&record.path), settings.analysis_max_side)?;
    let prompt = "分析这张图片的可见内容，用简体中文返回结果。不要猜测人物身份、地点或拍摄时间；看不清的文字不要编造。标题和建议文件名应简洁，文件名不含扩展名或路径字符。theme、scene、style 使用简短且稳定的中文词组，便于同类图片归集。严格遵循 JSON Schema，不要输出 Markdown。";
    let payload = json!({
      "model": settings.model,
      "stream": false,
      "format": analysis_schema(&settings.categories),
      "options": {"temperature": 0},
      "messages": [{"role": "user", "content": prompt, "images": [image]}]
    });
    let url = format!("{}/api/chat", settings.ollama_url.trim_end_matches('/'));
    let response: serde_json::Value = Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(app_error)?
        .post(url)
        .json(&payload)
        .send()
        .map_err(|_| "请求 Ollama 失败。请确认模型已加载且服务可用。".to_string())?
        .error_for_status()
        .map_err(app_error)?
        .json()
        .map_err(app_error)?;
    let content = response["message"]["content"]
        .as_str()
        .ok_or_else(|| "Ollama 没有返回识别内容。".to_string())?;
    serde_json::from_str(content).map_err(|_| "模型返回的内容不是符合要求的 JSON。".to_string())
}

#[tauri::command]
fn cancel_analysis(state: State<AppState>) -> Result<(), String> {
    *state.cancelled.lock().map_err(app_error)? = true;
    Ok(())
}

#[tauri::command]
fn analyze_images(
    app: AppHandle,
    state: State<AppState>,
    mut records: Vec<ImageRecord>,
    settings: AppSettings,
) -> Result<Vec<ImageRecord>, String> {
    *state.cancelled.lock().map_err(app_error)? = false;
    let total = records.len();
    for (index, record) in records.iter_mut().enumerate() {
        if *state.cancelled.lock().map_err(app_error)? {
            break;
        }
        let path = PathBuf::from(&record.path);
        authorize_path(&state, &path)?;
        let file = record.name.clone();
        let _ = app.emit("analysis-progress", AnalysisProgress { current: index + 1, total, file: file.clone(), status: "分析中".into() });
        match cached_analysis(&state, &record.sha256, &settings.model, settings.analysis_max_side)? {
            Some(result) => {
                record.analysis = Some(result);
                let _ = app.emit("analysis-progress", AnalysisProgress { current: index + 1, total, file, status: "已使用缓存".into() });
            }
            None => match ask_ollama(record, &settings) {
                Ok(result) => {
                    save_cached_analysis(&state, &record.sha256, &settings, &result)?;
                    record.analysis = Some(result);
                }
                Err(error) => record.error = Some(error),
            },
        }
    }
    Ok(records)
}

fn resolution_bucket(width: u32, height: u32) -> &'static str {
    match width.max(height) {
        0..=1000 => "≤1000px",
        1001..=2000 => "1001–2000px",
        2001..=4000 => "2001–4000px",
        _ => ">4000px",
    }
}

fn sanitize_component(value: &str, fallback: &str) -> String {
    let invalid = ['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\0'];
    let compact = value
        .chars()
        .map(|character| if invalid.contains(&character) || character.is_control() { '-' } else { character })
        .collect::<String>();
    let compact = compact.split_whitespace().collect::<Vec<_>>().join(" ");
    let compact = compact
        .trim_matches(|character: char| matches!(character, ' ' | '.' | '-'))
        .to_string();
    if compact.is_empty() { fallback.to_string() } else { compact.chars().take(80).collect() }
}

fn capture_date(path: &Path) -> String {
    if let Ok(file) = File::open(path) {
        let mut reader = BufReader::new(file);
        if let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) {
            if let Some(field) = exif.get_field(Tag::DateTimeOriginal, In::PRIMARY) {
                let value = field.display_value().with_unit(&exif).to_string();
                if value.len() >= 10 {
                    let digits: String = value.chars().filter(|character| character.is_ascii_digit()).take(8).collect();
                    if digits.len() == 8 { return digits; }
                }
            }
        }
    }
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map(|time| DateTime::<Local>::from(time).format("%Y%m%d").to_string())
        .unwrap_or_else(|_| Local::now().format("%Y%m%d").to_string())
}

fn collection_key(analysis: &AnalysisResult) -> String {
    format!("{}|{}|{}|{}", analysis.category, analysis.theme, analysis.scene, analysis.style)
}

fn collection_name(analysis: &AnalysisResult, count: usize) -> String {
    if count < 2 { return "未归集".into(); }
    analysis.tags.first().map(|tag| sanitize_component(tag, "图片集合")).unwrap_or_else(|| "图片集合".into())
}

#[tauri::command]
fn build_organize_plan(
    state: State<AppState>,
    records: Vec<ImageRecord>,
    target_root: String,
) -> Result<Vec<OrganizePlanItem>, String> {
    let root = PathBuf::from(target_root).canonicalize().map_err(app_error)?;
    authorize_path(&state, &root)?;
    let mut groups: HashMap<String, usize> = HashMap::new();
    for record in &records {
        if let Some(analysis) = &record.analysis {
            *groups.entry(collection_key(analysis)).or_default() += 1;
        }
    }
    let mut reserved = HashSet::new();
    let mut plans = Vec::new();
    for record in records {
        let Some(mut analysis) = record.analysis else { continue };
        let source = PathBuf::from(&record.path);
        authorize_path(&state, &source)?;
        let category = sanitize_component(&analysis.category, "其他");
        let bucket = resolution_bucket(record.width, record.height).to_string();
        let grouped = collection_name(&analysis, *groups.get(&collection_key(&analysis)).unwrap_or(&0));
        let collection = sanitize_component(analysis.collection.take().as_deref().unwrap_or(&grouped), "未归集");
        let title = sanitize_component(&analysis.suggested_filename, "未命名图片");
        let extension = sanitize_component(&record.extension, "jpg");
        let filename_base = format!("{}_{}_{}", capture_date(&source), category, title);
        let mut sequence = 0usize;
        let target = loop {
            let suffix = if sequence == 0 { String::new() } else { format!("-{sequence}") };
            let candidate = root.join(&category).join(&bucket).join(&collection).join(format!("{filename_base}{suffix}.{extension}"));
            if !candidate.exists() && reserved.insert(candidate.clone()) { break candidate; }
            sequence += 1;
        };
        plans.push(OrganizePlanItem {
            source: record.path,
            target: target.to_string_lossy().to_string(),
            selected: true,
            category,
            resolution_bucket: bucket,
            collection,
            filename: target.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_string(),
        });
    }
    Ok(plans)
}

fn move_file(source: &Path, target: &Path) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| "无效的目标路径。".to_string())?;
    fs::create_dir_all(parent).map_err(app_error)?;
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(source, target).map_err(app_error)?;
            fs::remove_file(source).map_err(app_error)
        }
    }
}

fn save_operation(state: &AppState, batch: &BatchOperation) -> Result<(), String> {
    let mut connection = open_db(&state.db_path)?;
    let transaction = connection.transaction().map_err(app_error)?;
    transaction
        .execute("INSERT INTO operations(id, created_at) VALUES (?1, ?2)", params![batch.id, batch.created_at])
        .map_err(app_error)?;
    for item in &batch.items {
        transaction
            .execute(
                "INSERT INTO operation_items(batch_id, source, target, undone, undo_error) VALUES (?1, ?2, ?3, 0, ?4)",
                params![batch.id, item.source, item.target, item.undo_error],
            )
            .map_err(app_error)?;
    }
    transaction.commit().map_err(app_error)
}

#[tauri::command]
fn execute_plan(state: State<AppState>, plans: Vec<OrganizePlanItem>) -> Result<BatchOperation, String> {
    let selected: Vec<_> = plans.into_iter().filter(|item| item.selected).collect();
    if selected.is_empty() { return Err("请至少选择一张图片。".into()); }
    let mut batch = BatchOperation { id: Uuid::new_v4().to_string(), created_at: Local::now().to_rfc3339(), items: Vec::new() };
    for plan in selected {
        let source = PathBuf::from(&plan.source);
        let target = PathBuf::from(&plan.target);
        authorize_path(&state, &source)?;
        authorize_path(&state, &target)?;
        if target.exists() {
            batch.items.push(OperationItem { source: plan.source, target: plan.target, moved: false, undo_error: Some("目标文件已存在，未覆盖。".into()) });
            continue;
        }
        match move_file(&source, &target) {
            Ok(()) => batch.items.push(OperationItem { source: plan.source, target: plan.target, moved: true, undo_error: None }),
            Err(error) => batch.items.push(OperationItem { source: plan.source, target: plan.target, moved: false, undo_error: Some(error) }),
        }
    }
    save_operation(&state, &batch)?;
    Ok(batch)
}

fn read_batch(connection: &Connection, batch_id: &str, created_at: String) -> Result<BatchOperation, String> {
    let mut statement = connection
        .prepare("SELECT source, target, undone, undo_error FROM operation_items WHERE batch_id = ?1 ORDER BY id")
        .map_err(app_error)?;
    let items = statement
        .query_map([batch_id], |row| {
            Ok(OperationItem {
                source: row.get(0)?,
                target: row.get(1)?,
                moved: row.get::<_, i64>(2)? == 0,
                undo_error: row.get(3)?,
            })
        })
        .map_err(app_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(app_error)?;
    Ok(BatchOperation { id: batch_id.to_string(), created_at, items })
}

#[tauri::command]
fn list_history(state: State<AppState>) -> Result<Vec<BatchOperation>, String> {
    let connection = open_db(&state.db_path)?;
    let mut statement = connection.prepare("SELECT id, created_at FROM operations ORDER BY created_at DESC").map_err(app_error)?;
    let rows = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(app_error)?;
    let mut batches = Vec::new();
    for row in rows {
        let (id, created_at) = row.map_err(app_error)?;
        batches.push(read_batch(&connection, &id, created_at)?);
    }
    Ok(batches)
}

#[tauri::command]
fn undo_batch(state: State<AppState>, batch_id: String) -> Result<BatchOperation, String> {
    let connection = open_db(&state.db_path)?;
    let created_at: String = connection.query_row("SELECT created_at FROM operations WHERE id = ?1", [&batch_id], |row| row.get(0)).map_err(app_error)?;
    let batch = read_batch(&connection, &batch_id, created_at)?;
    for item in &batch.items {
        if !item.moved { continue; }
        let source = PathBuf::from(&item.source);
        let target = PathBuf::from(&item.target);
        let outcome = if !target.exists() {
            Err("目标文件不存在，无法撤销。".to_string())
        } else if source.exists() {
            Err("原位置已有同名文件，无法撤销。".to_string())
        } else {
            move_file(&target, &source)
        };
        match outcome {
            Ok(()) => connection.execute("UPDATE operation_items SET undone = 1, undo_error = NULL WHERE batch_id = ?1 AND source = ?2 AND target = ?3", params![batch_id, item.source, item.target]).map_err(app_error)?,
            Err(error) => connection.execute("UPDATE operation_items SET undo_error = ?1 WHERE batch_id = ?2 AND source = ?3 AND target = ?4", params![error, batch_id, item.source, item.target]).map_err(app_error)?,
        };
    }
    let created_at: String = connection.query_row("SELECT created_at FROM operations WHERE id = ?1", [&batch_id], |row| row.get(0)).map_err(app_error)?;
    read_batch(&connection, &batch_id, created_at)
}

fn similarity(left: &str, right: &str) -> f64 {
    let (Ok(left), Ok(right)) = (u64::from_str_radix(left, 16), u64::from_str_radix(right, 16)) else { return 0.0; };
    (100.0 * (1.0 - (left ^ right).count_ones() as f64 / 64.0) * 100.0).round() / 100.0
}

#[tauri::command]
fn compare_duplicates(
    state: State<AppState>,
    left_root: String,
    right_root: String,
    threshold: f64,
) -> Result<Vec<DuplicateMatch>, String> {
    let left_root = PathBuf::from(left_root).canonicalize().map_err(app_error)?;
    let right_root = PathBuf::from(right_root).canonicalize().map_err(app_error)?;
    authorize_path(&state, &left_root)?;
    authorize_path(&state, &right_root)?;
    let left = scan_directory_impl(&left_root)?;
    let right = scan_directory_impl(&right_root)?;
    let mut matches = Vec::new();
    for first in &left {
        for second in &right {
            let exact = first.sha256 == second.sha256;
            let score = if exact { 100.0 } else { similarity(&first.perceptual_hash, &second.perceptual_hash) };
            if exact || score >= threshold.clamp(0.0, 100.0) {
                matches.push(DuplicateMatch { left: first.clone(), right: second.clone(), similarity: score, exact });
            }
        }
    }
    matches.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
    Ok(matches)
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            fs::create_dir_all(&data_dir)?;
            let db_path = data_dir.join("image-lab.sqlite3");
            init_db(&db_path).map_err(|error| std::io::Error::other(error))?;
            app.manage(AppState { db_path, roots: Mutex::new(Vec::new()), cancelled: Mutex::new(false) });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            authorize_directory,
            scan_directory,
            get_settings,
            save_settings,
            list_ollama_models,
            analyze_images,
            cancel_analysis,
            build_organize_plan,
            execute_plan,
            list_history,
            undo_batch,
            compare_duplicates
        ])
        .run(tauri::generate_context!())
        .expect("运行 Tauri 应用失败");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_follow_longest_side() {
        assert_eq!(resolution_bucket(1000, 800), "≤1000px");
        assert_eq!(resolution_bucket(1001, 300), "1001–2000px");
        assert_eq!(resolution_bucket(4001, 2000), ">4000px");
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(sanitize_component("a/b:*?", "fallback"), "a-b");
        assert_eq!(sanitize_component("...", "fallback"), "fallback");
    }

    #[test]
    fn hash_similarity_is_a_percentage() {
        assert_eq!(similarity("ffffffffffffffff", "ffffffffffffffff"), 100.0);
        assert_eq!(similarity("0000000000000000", "ffffffffffffffff"), 0.0);
    }
}
