use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::{DateTime, Local};
use image::{imageops::FilterType, DynamicImage, ImageFormat, ImageReader, Limits};
use reqwest::blocking::Client;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;
use walkdir::WalkDir;

const DEFAULT_CATEGORIES: [&str; 22] = [
    "人物",
    "宠物",
    "风景",
    "森林",
    "城市建筑",
    "食物",
    "商品",
    "文档",
    "截图",
    "车辆交通",
    "自然",
    "植物",
    "动物",
    "宇宙星空",
    "女性",
    "卡通动漫",
    "游戏",
    "抽象",
    "光影",
    "特写",
    "战争军事",
    "其他",
];

#[derive(Clone)]
struct AppState {
    db_path: PathBuf,
    roots: Arc<Mutex<Vec<PathBuf>>>,
    analysis_control: Arc<(Mutex<AnalysisControl>, Condvar)>,
    preview_cache: Arc<Mutex<HashMap<String, String>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnalysisControl {
    Idle,
    Running,
    Paused,
    Cancelled,
}

impl Default for AnalysisControl {
    fn default() -> Self {
        Self::Idle
    }
}

fn analysis_control_name(control: AnalysisControl) -> &'static str {
    match control {
        AnalysisControl::Idle => "idle",
        AnalysisControl::Running => "running",
        AnalysisControl::Paused => "paused",
        AnalysisControl::Cancelled => "cancelled",
    }
}

struct AnalysisRunGuard<'a> {
    state: &'a AppState,
}

impl Drop for AnalysisRunGuard<'_> {
    fn drop(&mut self) {
        let (control, wake) = &*self.state.analysis_control;
        if let Ok(mut control) = control.lock() {
            *control = AnalysisControl::Idle;
            wake.notify_all();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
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
            categories: DEFAULT_CATEGORIES
                .iter()
                .map(|value| value.to_string())
                .collect(),
            analysis_max_side: 800,
            duplicate_threshold: 90.0,
        }
    }
}

fn canonical_category_name(category: &str) -> &str {
    match category.trim() {
        "建筑" => "城市建筑",
        "动漫" => "卡通动漫",
        "战争" | "军事" => "战争军事",
        value => value,
    }
}

fn normalize_categories(categories: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    categories
        .into_iter()
        .map(|category| canonical_category_name(&category).to_string())
        .filter(|category| !category.is_empty() && seen.insert(category.clone()))
        .collect()
}

fn normalize_settings(mut settings: AppSettings) -> AppSettings {
    settings.categories = normalize_categories(settings.categories);
    settings
}

#[derive(Serialize, Clone)]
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
    let image = read_image_limited(path)?;
    let gray = image
        .resize_exact(9, 8, FilterType::Triangle)
        .grayscale()
        .to_luma8();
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

fn read_image_limited(path: &Path) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::open(path).map_err(app_error)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(20_000);
    limits.max_image_height = Some(20_000);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(app_error)
}

fn local_time(time: std::time::SystemTime) -> String {
    DateTime::<Local>::from(time).to_rfc3339()
}

fn scan_image(path: &Path, include_perceptual_hash: bool) -> Result<ImageRecord, String> {
    let metadata = fs::metadata(path).map_err(app_error)?;
    let (width, height) = image::image_dimensions(path).map_err(app_error)?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_string();
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    Ok(ImageRecord {
        path: path.to_string_lossy().to_string(),
        name,
        extension,
        size_bytes: metadata.len(),
        width,
        height,
        modified_at: metadata.modified().map(local_time).unwrap_or_default(),
        sha256: sha256_file(path)?,
        perceptual_hash: if include_perceptual_hash {
            dhash_file(path).unwrap_or_default()
        } else {
            String::new()
        },
        analysis: None,
        error: None,
    })
}

fn scan_directory_impl(
    root: &Path,
    app: Option<&AppHandle>,
    include_perceptual_hash: bool,
) -> Result<Vec<ImageRecord>, String> {
    let mut records = Vec::new();
    let mut processed = 0;
    let organized_root = root.join("已分类");
    for entry in WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| entry.path() != organized_root)
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if !entry.file_type().is_file() || !is_image(path) {
            continue;
        }
        processed += 1;
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        if let Some(app) = app {
            let _ = app.emit(
                "scan-progress",
                ScanProgress {
                    processed,
                    found: records.len(),
                    file: file.clone(),
                    status: "正在读取图片".into(),
                },
            );
        }
        match scan_image(path, include_perceptual_hash) {
            Ok(record) => records.push(record),
            Err(_) => continue,
        }
        if let Some(app) = app {
            let _ = app.emit(
                "scan-progress",
                ScanProgress {
                    processed,
                    found: records.len(),
                    file,
                    status: "已加入图片库".into(),
                },
            );
        }
    }
    records.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(records)
}

fn resolve_path(path: &Path) -> Result<PathBuf, String> {
    let mut missing_components = Vec::new();
    let mut current = path;
    while !current.exists() {
        let component = current
            .file_name()
            .ok_or_else(|| "无法解析文件路径。".to_string())?;
        missing_components.push(component.to_os_string());
        current = current
            .parent()
            .ok_or_else(|| "无法解析文件路径。".to_string())?;
    }
    let mut resolved = current.canonicalize().map_err(app_error)?;
    for component in missing_components.iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

#[derive(Serialize, Clone)]
struct AnalysisRecordUpdate {
    record: ImageRecord,
    current: usize,
    total: usize,
}

#[derive(Serialize, Clone)]
struct ScanProgress {
    processed: usize,
    found: usize,
    file: String,
    status: String,
}

#[derive(Serialize, Clone)]
struct AnalysisFinished {
    records: Vec<ImageRecord>,
    cancelled: bool,
    error: Option<String>,
}

fn authorize_path(state: &AppState, path: &Path) -> Result<PathBuf, String> {
    let resolved = resolve_path(path)?;
    let roots = state.roots.lock().map_err(app_error)?;
    if roots.iter().any(|root| resolved.starts_with(root)) {
        Ok(resolved)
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
async fn scan_directory(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<Vec<ImageRecord>, String> {
    let root = PathBuf::from(path).canonicalize().map_err(app_error)?;
    let root = authorize_path(&state, &root)?;
    scan_directory_impl(&root, Some(&app), false)
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> Result<AppSettings, String> {
    let connection = open_db(&state.db_path)?;
    let value: Option<String> = connection
        .query_row(
            "SELECT value FROM settings WHERE key = 'app_settings'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(app_error)?;
    value
        .map(|json| {
            serde_json::from_str(&json)
                .map(normalize_settings)
                .map_err(app_error)
        })
        .unwrap_or_else(|| Ok(AppSettings::default()))
}

#[tauri::command]
fn save_settings(state: State<AppState>, settings: AppSettings) -> Result<(), String> {
    let settings = normalize_settings(settings);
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
    let source = read_image_limited(path)?;
    let resized = source.thumbnail(max_side.max(1), max_side.max(1)).to_rgb8();
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(resized)
        .write_to(&mut output, ImageFormat::Jpeg)
        .map_err(app_error)?;
    Ok(BASE64.encode(output.into_inner()))
}

#[tauri::command]
async fn image_preview(state: State<'_, AppState>, path: String) -> Result<String, String> {
    let path = authorize_path(&state, Path::new(&path))?;
    let key = path.to_string_lossy().to_string();
    if let Some(preview) = state
        .preview_cache
        .lock()
        .map_err(app_error)?
        .get(&key)
        .cloned()
    {
        return Ok(preview);
    }
    let image = thumbnail_base64(&path, 320)?;
    let preview = format!("data:image/jpeg;base64,{image}");
    state
        .preview_cache
        .lock()
        .map_err(app_error)?
        .insert(key, preview.clone());
    Ok(preview)
}

fn cached_analysis(
    state: &AppState,
    hash: &str,
    model: &str,
    max_side: u32,
) -> Result<Option<AnalysisResult>, String> {
    let connection = open_db(&state.db_path)?;
    let value: Option<String> = connection
        .query_row(
            "SELECT result_json FROM analysis_cache WHERE content_hash = ?1 AND model = ?2 AND max_side = ?3",
            params![hash, model, max_side],
            |row| row.get(0),
        )
        .optional()
        .map_err(app_error)?;
    let result = value
        .map(|json| serde_json::from_str(&json).map_err(app_error))
        .transpose()?;
    Ok(result.filter(has_meaningful_analysis))
}

fn save_cached_analysis(
    state: &AppState,
    hash: &str,
    settings: &AppSettings,
    result: &AnalysisResult,
) -> Result<(), String> {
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

fn refine_category(mut result: AnalysisResult, settings: &AppSettings) -> AnalysisResult {
    let evidence = [
        result.title.as_str(),
        result.summary.as_str(),
        result.theme.as_str(),
        result.scene.as_str(),
        result.style.as_str(),
        result.visible_text.as_str(),
    ]
    .into_iter()
    .chain(result.tags.iter().map(String::as_str))
    .collect::<Vec<_>>()
    .join(" ");
    if let Some(category) = settings
        .categories
        .iter()
        .find(|category| category.trim() == canonical_category_name(result.category.trim()))
    {
        result.category = category.clone();
    }
    let tagged_preset_category = settings
        .categories
        .iter()
        .filter(|category| !matches!(category.trim(), "人物" | "女性" | "其他"))
        .filter(|category| result.tags.iter().any(|tag| tag.trim() == category.trim()))
        .max_by_key(|category| category.chars().count())
        .cloned();

    // A matching preconfigured tag is more specific than 人物/女性. For example,
    // 水滴 + 特写 belongs to 特写, and an illustrated woman tagged 动漫 belongs to 动漫.
    if let Some(category) = tagged_preset_category {
        result.category = category;
        return result;
    }

    let is_people_or_other = matches!(result.category.trim(), "人物" | "女性" | "其他");
    if is_people_or_other {
        // These visual categories take precedence over a generic person label. This also
        // repairs cached analyses created before the category names were refined.
        let visual_categories: [(&[&str], &[&str]); 11] = [
            (
                &["战争军事", "战争", "军事"],
                &[
                    "战争",
                    "军事",
                    "战斗机",
                    "战机",
                    "导弹",
                    "空中编队",
                    "军机",
                    "武器",
                    "军装",
                    "坦克",
                    "战场",
                    "火炮",
                    "空战",
                    "舰艇",
                    "飞行表演",
                    "喷烟",
                ],
            ),
            (
                &["游戏"],
                &["游戏", "游戏画面", "游戏截图", "虚拟场景", "界面", "hud"],
            ),
            (
                &["卡通动漫", "动漫"],
                &["卡通", "动漫", "动画", "二次元", "漫画", "插画"],
            ),
            (
                &["特写"],
                &[
                    "特写",
                    "微距",
                    "近景",
                    "水滴",
                    "雨滴",
                    "露珠",
                    "纹理",
                    "玻璃表面",
                ],
            ),
            (
                &["森林"],
                &["森林", "树林", "林间", "林地", "丛林", "树冠", "树干"],
            ),
            (
                &["城市建筑", "建筑"],
                &["城市", "建筑", "大厦", "高楼", "天际线", "街道", "城市夜景"],
            ),
            (
                &["文档"],
                &["文档", "古籍", "书籍", "地图", "手稿", "卷轴", "纸张"],
            ),
            (
                &["车辆交通", "交通"],
                &[
                    "帆船",
                    "游艇",
                    "船舶",
                    "汽车",
                    "越野车",
                    "改装越野车",
                    "皮卡",
                    "摩托车",
                    "列车",
                    "民航",
                    "航行",
                    "航海",
                ],
            ),
            (
                &["宇宙星空", "星空"],
                &[
                    "星空", "星系", "星云", "宇宙", "银河", "行星", "地球", "月球", "夜空",
                ],
            ),
            (
                &["自然"],
                &[
                    "自然", "落叶", "山峰", "山脉", "湖泊", "河流", "海洋", "瀑布", "田野",
                ],
            ),
            (
                &["光影"],
                &["光影", "光束", "光线", "彩光", "耀斑", "散景", "霓虹"],
            ),
        ];
        if let Some(category) = visual_categories
            .iter()
            .find_map(|(category_names, keywords)| {
                keywords
                    .iter()
                    .any(|keyword| evidence.contains(keyword))
                    .then(|| {
                        category_names.iter().find_map(|category_name| {
                            settings
                                .categories
                                .iter()
                                .find(|configured| configured.trim() == *category_name)
                                .cloned()
                        })
                    })
                    .flatten()
            })
        {
            result.category = category;
            return result;
        }
    }

    let female_words = [
        "女性",
        "女子",
        "女孩",
        "女人",
        "美女",
        "女士",
        "女孩子",
        "少女",
    ];
    let people_words = [
        "人物", "人像", "模特", "肖像", "角色", "男性", "男人", "男孩", "女士", "女性", "女子",
        "女孩", "女人", "美女", "少女",
    ];
    let has_female_subject = female_words.iter().any(|word| evidence.contains(word));
    let has_people_subject = people_words.iter().any(|word| evidence.contains(word));
    let has_space_theme = [
        "星空", "星系", "星云", "宇宙", "银河", "行星", "地球", "月球", "夜空",
    ]
    .iter()
    .any(|word| evidence.contains(word));
    let people_category = settings
        .categories
        .iter()
        .find(|category| category.trim() == "人物")
        .cloned()
        .unwrap_or_else(|| "人物".into());
    let female_category = settings
        .categories
        .iter()
        .find(|category| category.trim() == "女性")
        .cloned();
    // A visible person is always the primary subject, even with a starry background.
    if has_people_subject {
        if has_female_subject {
            if let Some(category) = female_category {
                result.category = category;
            }
        } else if result.category.trim() == "星空" || result.category.trim() == "其他" {
            result.category = people_category;
        }
        return result;
    }

    // Only use 星空 for a human-free space scene. A starry background alone cannot
    // override a woman, man, or character.
    if is_people_or_other && has_space_theme {
        if let Some(category) = settings
            .categories
            .iter()
            .find(|category| category.trim() == "星空")
        {
            result.category = category.clone();
            return result;
        }
    }

    // A generic person label is not a safe fallback. If no person is actually described
    // and no configured visual category matched, keep the image in 其他 for review.
    if is_people_or_other && !has_people_subject {
        if let Some(category) = settings
            .categories
            .iter()
            .find(|category| category.trim() == "其他")
        {
            result.category = category.clone();
        }
        return result;
    }

    if result.category.trim() == "人物" && has_female_subject {
        if let Some(category) = female_category {
            result.category = category;
        }
    }
    result
}

fn text_field(object: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn parse_analysis_content(content: &str, settings: &AppSettings) -> Result<AnalysisResult, String> {
    let trimmed = content.trim();
    let value = serde_json::from_str::<serde_json::Value>(trimmed)
        .or_else(|_| {
            let start = trimmed.find('{').ok_or_else(|| {
                serde_json::Error::io(std::io::Error::other("missing JSON object"))
            })?;
            let end = trimmed.rfind('}').ok_or_else(|| {
                serde_json::Error::io(std::io::Error::other("missing JSON object"))
            })?;
            serde_json::from_str::<serde_json::Value>(&trimmed[start..=end])
        })
        .map_err(|_| {
            let snippet: String = trimmed.chars().take(160).collect();
            format!("模型返回内容无法解析为 JSON（回复开头：{snippet}）")
        })?;
    let object = value
        .as_object()
        .ok_or_else(|| "模型返回的 JSON 不是对象。".to_string())?;
    let title = text_field(object, "title");
    let suggested_filename = text_field(object, "suggested_filename");
    let tags = match object.get("tags") {
        Some(serde_json::Value::Array(values)) => values
            .iter()
            .filter_map(|value| value.as_str())
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::String(value)) => value
            .split(['，', ',', '、'])
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    let mut result = AnalysisResult {
        title: if title.is_empty() {
            "未命名图片".into()
        } else {
            title.clone()
        },
        suggested_filename: if suggested_filename.is_empty() {
            title
        } else {
            suggested_filename
        },
        category: text_field(object, "category"),
        tags,
        visible_text: text_field(object, "visible_text"),
        summary: text_field(object, "summary"),
        theme: text_field(object, "theme"),
        scene: text_field(object, "scene"),
        style: text_field(object, "style"),
        confidence: object
            .get("confidence")
            .and_then(serde_json::Value::as_f64)
            .or_else(|| {
                object
                    .get("confidence")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|value| value.parse().ok())
            })
            .unwrap_or(0.0),
    };
    if !settings
        .categories
        .iter()
        .any(|category| category == &result.category)
    {
        result.category = settings
            .categories
            .iter()
            .find(|category| category.as_str() == "其他")
            .cloned()
            .unwrap_or_else(|| "其他".into());
    }
    Ok(result)
}

fn has_meaningful_analysis(result: &AnalysisResult) -> bool {
    (!result.title.trim().is_empty() && result.title.trim() != "未命名图片")
        || !result.summary.trim().is_empty()
        || !result.tags.is_empty()
}

fn ask_ollama(record: &ImageRecord, settings: &AppSettings) -> Result<AnalysisResult, String> {
    let image = thumbnail_base64(Path::new(&record.path), settings.analysis_max_side)?;
    let prompt = "分析这张图片的可见内容，用简体中文返回结果。不要猜测人物身份、地点或拍摄时间；看不清的文字不要编造。分类必须反映画面最主要的可见主体，只有存在清晰可见的人类或人物角色时才能选“人物”或“女性”，不能因壁纸、场景、标题或标签而臆测人物。若候选分类中存在“星空”，且主体为星空、星系、星云、宇宙、银河、行星、地球或月球，必须选“星空”而非“人物”。若候选分类中存在“女性”，且图片主体为女性、女孩、女士或美女，必须选“女性”而不是“人物”；“人物”仅用于性别无法确定或不适合细分的真实人物或角色。标题和建议文件名应包含主体、环境和显著视觉特征，使用 8–24 个简体中文字符，便于日后检索；文件名不含扩展名或路径字符。theme、scene、style 使用简短且稳定的中文词组，便于同类图片归集。严格遵循 JSON Schema，不要输出 Markdown。";
    let url = format!("{}/api/chat", settings.ollama_url.trim_end_matches('/'));
    let formats = [
        ("严格结构化输出", analysis_schema(&settings.categories)),
        ("兼容 JSON 输出", json!("json")),
    ];
    let client = Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(app_error)?;
    let mut failures = Vec::new();

    for (mode, format) in formats {
        let payload = json!({
          "model": settings.model,
          "stream": false,
          "format": format,
          "think": false,
          "options": {"temperature": 0, "num_predict": 480},
          "messages": [{"role": "user", "content": prompt, "images": [image]}]
        });
        let response = client
            .post(&url)
            .json(&payload)
            .send()
            .map_err(|_| "请求 Ollama 失败。请确认模型已加载且服务可用。".to_string())?
            .error_for_status()
            .map_err(app_error)?
            .json::<serde_json::Value>()
            .map_err(app_error)?;
        // Qwen3-VL currently returns its JSON in `thinking` on some Ollama builds,
        // even when `think` is disabled. Treat it as a compatibility fallback.
        let content = response["message"]["content"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| response["message"]["thinking"].as_str())
            .unwrap_or_default();
        if content.trim().is_empty() {
            let done = response["done"]
                .as_bool()
                .map(|value| value.to_string())
                .unwrap_or_else(|| "缺失".into());
            let reason = response["done_reason"].as_str().unwrap_or("缺失");
            let detail = format!("{mode}：Ollama 返回空内容（done={done}，原因={reason}）");
            eprintln!("图片分析 {mode} 失败：{detail}");
            failures.push(detail);
            continue;
        }
        match parse_analysis_content(content, settings) {
            Ok(result) if has_meaningful_analysis(&result) => return Ok(result),
            Ok(_) => {
                let error = "模型只返回了空分类，没有提供可用于判断主体的描述。".to_string();
                eprintln!("图片分析 {mode} 失败：{error}");
                failures.push(format!("{mode}：{error}"));
            }
            Err(error) => {
                eprintln!("图片分析 {mode} 失败：{error}");
                failures.push(format!("{mode}：{error}"));
            }
        }
    }
    Err(format!(
        "Ollama 连续两次未返回可用 JSON，已保留此图片供稍后重试。{}",
        if failures.is_empty() {
            String::new()
        } else {
            format!("（{}）", failures.join("；"))
        }
    ))
}

#[tauri::command]
fn cancel_analysis(state: State<AppState>) -> Result<(), String> {
    let (control, wake) = &*state.analysis_control;
    *control.lock().map_err(app_error)? = AnalysisControl::Cancelled;
    wake.notify_all();
    Ok(())
}

#[tauri::command]
fn get_analysis_status(state: State<AppState>) -> Result<String, String> {
    let (control, _) = &*state.analysis_control;
    Ok(analysis_control_name(*control.lock().map_err(app_error)?).to_string())
}

#[tauri::command]
fn pause_analysis(state: State<AppState>) -> Result<(), String> {
    let (control, _) = &*state.analysis_control;
    let mut control = control.lock().map_err(app_error)?;
    if *control == AnalysisControl::Running {
        *control = AnalysisControl::Paused;
    }
    Ok(())
}

#[tauri::command]
fn resume_analysis(state: State<AppState>) -> Result<(), String> {
    let (control, wake) = &*state.analysis_control;
    let mut control = control.lock().map_err(app_error)?;
    if *control == AnalysisControl::Paused {
        *control = AnalysisControl::Running;
        wake.notify_all();
    }
    Ok(())
}

fn wait_for_analysis_control(
    app: &AppHandle,
    state: &AppState,
    current: usize,
    total: usize,
) -> Result<bool, String> {
    let (control, wake) = &*state.analysis_control;
    let mut control = control.lock().map_err(app_error)?;
    while *control == AnalysisControl::Paused {
        let _ = app.emit(
            "analysis-progress",
            AnalysisProgress {
                current,
                total,
                file: String::new(),
                status: "已暂停，等待继续".into(),
            },
        );
        control = wake.wait(control).map_err(app_error)?;
    }
    Ok(*control != AnalysisControl::Cancelled)
}

fn analyze_images_impl(
    app: AppHandle,
    state: &AppState,
    mut records: Vec<ImageRecord>,
    settings: AppSettings,
) -> Result<Vec<ImageRecord>, String> {
    let total = records
        .iter()
        .filter(|record| record.analysis.is_none())
        .count();
    let mut completed = 0;
    for record in records.iter_mut() {
        if record.analysis.is_some() {
            continue;
        }
        if !wait_for_analysis_control(&app, state, completed, total)? {
            let _ = app.emit(
                "analysis-progress",
                AnalysisProgress {
                    current: completed,
                    total,
                    file: String::new(),
                    status: "已取消，已完成的结果已保留".into(),
                },
            );
            break;
        }
        authorize_path(&state, Path::new(&record.path))?;
        let file = record.name.clone();
        let _ = app.emit(
            "analysis-progress",
            AnalysisProgress {
                current: completed,
                total,
                file: file.clone(),
                status: "分析中".into(),
            },
        );
        match cached_analysis(
            &state,
            &record.sha256,
            &settings.model,
            settings.analysis_max_side,
        )? {
            Some(result) => {
                record.analysis = Some(refine_category(result, &settings));
                record.error = None;
            }
            None => match ask_ollama(record, &settings) {
                Ok(result) => {
                    let result = refine_category(result, &settings);
                    save_cached_analysis(&state, &record.sha256, &settings, &result)?;
                    record.analysis = Some(result);
                    record.error = None;
                }
                Err(error) => record.error = Some(error),
            },
        }
        completed += 1;
        let _ = app.emit(
            "analysis-record",
            AnalysisRecordUpdate {
                record: record.clone(),
                current: completed,
                total,
            },
        );
        if record.error.is_some() {
            let _ = app.emit(
                "analysis-progress",
                AnalysisProgress {
                    current: completed,
                    total,
                    file,
                    status: "识别失败，继续下一张".into(),
                },
            );
        } else if record.analysis.is_some() {
            let _ = app.emit(
                "analysis-progress",
                AnalysisProgress {
                    current: completed,
                    total,
                    file,
                    status: "已完成".into(),
                },
            );
        }
    }
    Ok(records)
}

#[tauri::command]
fn analyze_images(
    app: AppHandle,
    state: State<AppState>,
    records: Vec<ImageRecord>,
    settings: AppSettings,
) -> Result<(), String> {
    {
        let (control, _) = &*state.analysis_control;
        let mut control = control.lock().map_err(app_error)?;
        if matches!(*control, AnalysisControl::Running | AnalysisControl::Paused) {
            return Err("已有图片分析任务正在运行。".into());
        }
        *control = AnalysisControl::Running;
    }

    let worker_state = state.inner().clone();
    let settings = normalize_settings(settings);
    std::thread::spawn(move || {
        let _reset_when_finished = AnalysisRunGuard {
            state: &worker_state,
        };
        let outcome = analyze_images_impl(app.clone(), &worker_state, records, settings);
        let cancelled = worker_state
            .analysis_control
            .0
            .lock()
            .map(|control| *control == AnalysisControl::Cancelled)
            .unwrap_or(false);
        let finished = match outcome {
            Ok(records) => AnalysisFinished {
                records,
                cancelled,
                error: None,
            },
            Err(error) => AnalysisFinished {
                records: Vec::new(),
                cancelled,
                error: Some(error),
            },
        };
        let _ = app.emit("analysis-finished", finished);
    });
    Ok(())
}

fn sanitize_component(value: &str, fallback: &str) -> String {
    let invalid = ['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\0'];
    let compact = value
        .chars()
        .map(|character| {
            if invalid.contains(&character) || character.is_control() {
                '-'
            } else {
                character
            }
        })
        .collect::<String>();
    let compact = compact.split_whitespace().collect::<Vec<_>>().join(" ");
    let compact = compact
        .trim_matches(|character: char| matches!(character, ' ' | '.' | '-'))
        .to_string();
    if compact.is_empty() {
        fallback.to_string()
    } else {
        compact.chars().take(80).collect()
    }
}

#[tauri::command]
fn default_output_directory(state: State<AppState>, source_root: String) -> Result<String, String> {
    let source = authorize_path(&state, Path::new(&source_root))?;
    if !source.is_dir() {
        return Err("图片来源目录无效。".into());
    }
    Ok(source.join("已分类").to_string_lossy().to_string())
}

fn without_image_extension(value: &str) -> String {
    let trimmed = value.trim();
    let lower = trimmed.to_lowercase();
    for extension in [".jpg", ".jpeg", ".png", ".webp", ".bmp", ".gif"] {
        if lower.ends_with(extension) {
            return trimmed[..trimmed.len() - extension.len()]
                .trim_end()
                .to_string();
        }
    }
    trimmed.to_string()
}

fn detailed_filename_description(analysis: &AnalysisResult) -> String {
    let mut parts = Vec::new();
    for value in [
        without_image_extension(&analysis.suggested_filename),
        analysis.theme.trim().to_string(),
        analysis.scene.trim().to_string(),
    ] {
        if !value.is_empty() && !parts.iter().any(|part: &String| part == &value) {
            parts.push(value);
        }
    }
    parts.join("_")
}

#[tauri::command]
fn build_organize_plan(
    state: State<AppState>,
    records: Vec<ImageRecord>,
    target_root: String,
    settings: AppSettings,
) -> Result<Vec<OrganizePlanItem>, String> {
    let settings = normalize_settings(settings);
    let root = authorize_path(&state, Path::new(&target_root))?;
    let records: Vec<ImageRecord> = records
        .into_iter()
        .map(|mut record| {
            record.analysis = record
                .analysis
                .map(|analysis| refine_category(analysis, &settings));
            record
        })
        .collect();
    let mut reserved = HashSet::new();
    let mut plans = Vec::new();
    for record in records {
        let Some(analysis) = record.analysis else {
            continue;
        };
        authorize_path(&state, Path::new(&record.path))?;
        let category = sanitize_component(&analysis.category, "其他");
        let title = sanitize_component(&detailed_filename_description(&analysis), "未命名图片");
        let extension = sanitize_component(&record.extension, "jpg");
        let filename_base = format!("{}_{}", category, title);
        let mut sequence = 0usize;
        let target = loop {
            let suffix = if sequence == 0 {
                String::new()
            } else {
                format!("-{sequence}")
            };
            let directory = root.join(&category);
            let candidate = directory.join(format!("{filename_base}{suffix}.{extension}"));
            if !candidate.exists() && reserved.insert(candidate.clone()) {
                break candidate;
            }
            sequence += 1;
        };
        plans.push(OrganizePlanItem {
            source: record.path,
            target: target.to_string_lossy().to_string(),
            selected: true,
            category,
            filename: target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string(),
        });
    }
    Ok(plans)
}

fn copy_then_remove(source: &Path, target: &Path) -> Result<(), String> {
    fs::copy(source, target).map_err(app_error)?;
    fs::remove_file(source).map_err(app_error)
}

fn move_file(source: &Path, target: &Path) -> Result<(), String> {
    if target.exists() {
        return Err("目标文件已存在，未覆盖。".into());
    }
    let parent = target
        .parent()
        .ok_or_else(|| "无效的目标路径。".to_string())?;
    fs::create_dir_all(parent).map_err(app_error)?;
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(_) => copy_then_remove(source, target),
    }
}

fn save_operation(state: &AppState, batch: &BatchOperation) -> Result<(), String> {
    let mut connection = open_db(&state.db_path)?;
    let transaction = connection.transaction().map_err(app_error)?;
    transaction
        .execute(
            "INSERT INTO operations(id, created_at) VALUES (?1, ?2)",
            params![batch.id, batch.created_at],
        )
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
fn execute_plan(
    state: State<AppState>,
    plans: Vec<OrganizePlanItem>,
) -> Result<BatchOperation, String> {
    let selected: Vec<_> = plans.into_iter().filter(|item| item.selected).collect();
    if selected.is_empty() {
        return Err("请至少选择一张图片。".into());
    }
    let mut batch = BatchOperation {
        id: Uuid::new_v4().to_string(),
        created_at: Local::now().to_rfc3339(),
        items: Vec::new(),
    };
    for plan in selected {
        let source = authorize_path(&state, Path::new(&plan.source))?;
        let target = authorize_path(&state, Path::new(&plan.target))?;
        if target.exists() {
            batch.items.push(OperationItem {
                source: source.to_string_lossy().to_string(),
                target: target.to_string_lossy().to_string(),
                moved: false,
                undo_error: Some("目标文件已存在，未覆盖。".into()),
            });
            continue;
        }
        match move_file(&source, &target) {
            Ok(()) => batch.items.push(OperationItem {
                source: source.to_string_lossy().to_string(),
                target: target.to_string_lossy().to_string(),
                moved: true,
                undo_error: None,
            }),
            Err(error) => batch.items.push(OperationItem {
                source: source.to_string_lossy().to_string(),
                target: target.to_string_lossy().to_string(),
                moved: false,
                undo_error: Some(error),
            }),
        }
    }
    save_operation(&state, &batch)?;
    Ok(batch)
}

fn read_batch(
    connection: &Connection,
    batch_id: &str,
    created_at: String,
) -> Result<BatchOperation, String> {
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
    Ok(BatchOperation {
        id: batch_id.to_string(),
        created_at,
        items,
    })
}

#[tauri::command]
fn list_history(state: State<AppState>) -> Result<Vec<BatchOperation>, String> {
    let connection = open_db(&state.db_path)?;
    let mut statement = connection
        .prepare("SELECT id, created_at FROM operations ORDER BY created_at DESC")
        .map_err(app_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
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
    let created_at: String = connection
        .query_row(
            "SELECT created_at FROM operations WHERE id = ?1",
            [&batch_id],
            |row| row.get(0),
        )
        .map_err(app_error)?;
    let batch = read_batch(&connection, &batch_id, created_at)?;
    for item in &batch.items {
        if !item.moved {
            continue;
        }
        let source = authorize_path(&state, Path::new(&item.source))?;
        let target = authorize_path(&state, Path::new(&item.target))?;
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
    let created_at: String = connection
        .query_row(
            "SELECT created_at FROM operations WHERE id = ?1",
            [&batch_id],
            |row| row.get(0),
        )
        .map_err(app_error)?;
    read_batch(&connection, &batch_id, created_at)
}

fn similarity(left: &str, right: &str) -> f64 {
    let (Ok(left), Ok(right)) = (
        u64::from_str_radix(left, 16),
        u64::from_str_radix(right, 16),
    ) else {
        return 0.0;
    };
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
    let right_root = PathBuf::from(right_root)
        .canonicalize()
        .map_err(app_error)?;
    let left_root = authorize_path(&state, &left_root)?;
    let right_root = authorize_path(&state, &right_root)?;
    let left = scan_directory_impl(&left_root, None, true)?;
    let right = scan_directory_impl(&right_root, None, true)?;
    let mut matches = Vec::new();
    for first in &left {
        for second in &right {
            let exact = first.sha256 == second.sha256;
            let score = if exact {
                100.0
            } else {
                similarity(&first.perceptual_hash, &second.perceptual_hash)
            };
            if exact || score >= threshold.clamp(0.0, 100.0) {
                matches.push(DuplicateMatch {
                    left: first.clone(),
                    right: second.clone(),
                    similarity: score,
                    exact,
                });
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
            app.manage(AppState {
                db_path,
                roots: Arc::new(Mutex::new(Vec::new())),
                analysis_control: Arc::new((Mutex::new(AnalysisControl::Idle), Condvar::new())),
                preview_cache: Arc::new(Mutex::new(HashMap::new())),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            authorize_directory,
            scan_directory,
            get_settings,
            save_settings,
            list_ollama_models,
            image_preview,
            analyze_images,
            get_analysis_status,
            cancel_analysis,
            pause_analysis,
            resume_analysis,
            default_output_directory,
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

    fn test_directory(label: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("ollama-image-lab-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(sanitize_component("a/b:*?", "fallback"), "a-b");
        assert_eq!(sanitize_component("...", "fallback"), "fallback");
        assert_eq!(without_image_extension("风景.jpg"), "风景");
        let analysis = AnalysisResult {
            suggested_filename: "山峰日落.jpg".into(),
            theme: "自然风光".into(),
            scene: "山地日落".into(),
            ..Default::default()
        };
        assert_eq!(
            detailed_filename_description(&analysis),
            "山峰日落_自然风光_山地日落"
        );
    }

    #[test]
    fn analysis_parser_accepts_json_wrapped_in_markdown() {
        let settings = AppSettings::default();
        let content = "说明如下：\n```json\n{\"title\":\"山峰日落\",\"suggested_filename\":\"山峰日落.jpg\",\"category\":\"风景\",\"tags\":\"山峰，日落\",\"summary\":\"日落中的山峰\",\"theme\":\"自然风光\",\"scene\":\"山地日落\",\"style\":\"写实\",\"confidence\":\"0.9\"}\n```";
        let result = parse_analysis_content(content, &settings).unwrap();
        assert_eq!(result.category, "风景");
        assert_eq!(result.tags, vec!["山峰", "日落"]);
        assert_eq!(result.confidence, 0.9);
    }

    #[test]
    fn starry_scenes_are_not_kept_in_people_category() {
        let mut settings = AppSettings::default();
        settings.categories.push("星空".into());
        let result = refine_category(
            AnalysisResult {
                category: "人物".into(),
                summary: "画面展示地球上方的星空和星座连线。".into(),
                tags: vec!["地球".into(), "星空".into(), "宇宙".into()],
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(result.category, "星空");
    }

    #[test]
    fn women_are_not_moved_to_starry_category_by_background_words() {
        let mut settings = AppSettings::default();
        settings.categories.extend(["星空".into(), "女性".into()]);
        let result = refine_category(
            AnalysisResult {
                category: "星空".into(),
                title: "梦幻少女星空背景".into(),
                summary: "一名女性站在海边。".into(),
                tags: vec!["女性".into(), "星空背景".into()],
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(result.category, "女性");
    }

    #[test]
    fn specific_preset_tag_beats_people_category() {
        let mut settings = AppSettings::default();
        settings
            .categories
            .extend(["特写".into(), "动漫".into(), "女性".into()]);
        let closeup = refine_category(
            AnalysisResult {
                category: "人物".into(),
                tags: vec!["水滴".into(), "玻璃".into(), "特写".into()],
                summary: "玻璃表面的水滴特写。".into(),
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(closeup.category, "特写");

        let anime = refine_category(
            AnalysisResult {
                category: "女性".into(),
                tags: vec!["动漫".into(), "水花".into(), "少女".into()],
                summary: "一名动漫少女。".into(),
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(anime.category, "动漫");
    }

    #[test]
    fn visual_evidence_repairs_generic_people_categories() {
        let settings = AppSettings::default();
        let cases = [
            ("彩色光束背景", "光影"),
            ("雨滴玻璃表面微距", "特写"),
            ("柔光落叶自然景观", "自然"),
            ("阳光穿过森林树冠", "森林"),
            ("卡通孔雀动画插画", "卡通动漫"),
            ("城市夜景高楼天际线", "城市建筑"),
            ("游戏画面虚拟场景", "游戏"),
        ];

        for (summary, expected_category) in cases {
            let result = refine_category(
                AnalysisResult {
                    category: "人物".into(),
                    summary: summary.into(),
                    ..Default::default()
                },
                &settings,
            );
            assert_eq!(result.category, expected_category, "{summary}");
        }
    }

    #[test]
    fn legacy_category_names_are_migrated() {
        let settings = normalize_settings(AppSettings {
            categories: vec!["建筑".into(), "动漫".into(), "战争".into(), "建筑".into()],
            ..AppSettings::default()
        });
        assert_eq!(
            settings.categories,
            vec!["城市建筑", "卡通动漫", "战争军事"]
        );
    }

    #[test]
    fn military_evidence_uses_the_war_category() {
        let settings = AppSettings::default();
        let result = refine_category(
            AnalysisResult {
                category: "人物".into(),
                summary: "两架迷彩涂装战斗机在沙漠上空飞行，前方战机正发射导弹。".into(),
                tags: vec!["战斗机".into(), "导弹".into(), "空中编队".into()],
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(result.category, "战争军事");
    }

    #[test]
    fn vehicle_and_uncategorized_images_do_not_stay_in_people() {
        let settings = AppSettings::default();
        let vehicle = refine_category(
            AnalysisResult {
                category: "人物".into(),
                summary: "一辆锈迹斑斑的改装越野车在荒漠公路上行驶。".into(),
                tags: vec!["越野车".into(), "废土风格".into()],
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(vehicle.category, "车辆交通");

        let uncategorized = refine_category(
            AnalysisResult {
                category: "人物".into(),
                summary: "被紫色火焰环绕的钢铁手套徽章，背景为深色。".into(),
                tags: vec!["钢铁手套".into(), "火焰".into(), "徽章".into()],
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(uncategorized.category, "其他");
    }

    #[test]
    fn airshow_smoke_is_treated_as_military() {
        let settings = AppSettings::default();
        let result = refine_category(
            AnalysisResult {
                category: "人物".into(),
                summary: "一架白色飞机在空中进行喷烟飞行表演。".into(),
                tags: vec!["飞机".into(), "喷烟".into(), "表演".into()],
                ..Default::default()
            },
            &settings,
        );
        assert_eq!(result.category, "战争军事");
    }

    #[test]
    fn empty_model_result_is_not_accepted() {
        assert!(!has_meaningful_analysis(&AnalysisResult::default()));
        assert!(has_meaningful_analysis(&AnalysisResult {
            title: "海边女性".into(),
            ..Default::default()
        }));
    }

    #[test]
    fn hash_similarity_is_a_percentage() {
        assert_eq!(similarity("ffffffffffffffff", "ffffffffffffffff"), 100.0);
        assert_eq!(similarity("0000000000000000", "ffffffffffffffff"), 0.0);
    }

    #[test]
    fn authorization_rejects_parent_path_escape() {
        let base = test_directory("authorization");
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let state = AppState {
            db_path: base.join("test.sqlite3"),
            roots: Arc::new(Mutex::new(vec![allowed.canonicalize().unwrap()])),
            analysis_control: Arc::new((Mutex::new(AnalysisControl::Idle), Condvar::new())),
            preview_cache: Arc::new(Mutex::new(HashMap::new())),
        };

        assert!(authorize_path(&state, &allowed.join("future-file.jpg")).is_ok());
        assert!(authorize_path(
            &state,
            &allowed.join("..").join("outside").join("escape.jpg")
        )
        .is_err());

        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn move_refuses_existing_target_without_touching_source() {
        let base = test_directory("collision");
        let source = base.join("source.jpg");
        let target = base.join("target.jpg");
        fs::write(&source, b"source").unwrap();
        fs::write(&target, b"target").unwrap();

        assert!(move_file(&source, &target).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&target).unwrap(), b"target");

        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn copy_fallback_preserves_contents_and_removes_source() {
        let base = test_directory("fallback");
        let source = base.join("source.jpg");
        let target = base.join("nested").join("target.jpg");
        fs::write(&source, b"image-bytes").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();

        copy_then_remove(&source, &target).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"image-bytes");

        fs::remove_dir_all(base).unwrap();
    }
}
