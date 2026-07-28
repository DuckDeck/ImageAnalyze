# Ollama 本地图片整理

一个跨平台桌面应用：扫描本地图片目录，使用本机 Ollama 识别图片内容，生成可审核的分类、重命名与移动计划；还可比较两个目录中的完全重复和视觉近似图片。

原有的单图片 PowerShell 实验仍保留：运行 `start-image-lab.cmd`。新的跨平台应用从 `start-desktop.cmd` 或下方开发命令启动。

## 已实现功能

- 递归扫描 JPG、JPEG、PNG、WebP、BMP、GIF 图片，并读取尺寸、文件大小与哈希。
- 以长边 800px 的副本发送给本机 Ollama；默认模型为 `qwen2.5vl:3b`，可在设置中切换已安装模型。
- 输出分类、标题、标签、主题、场景、风格和置信度；相同主题、场景、风格的图片会归为集合。
- 先预览，再移动原图至 `分类/尺寸区间/集合` 目录。不会覆盖已有文件，支持按批次撤销。
- 通过 SHA-256 找完全重复文件，通过 dHash 找视觉近似图片；相似度阈值默认 90%，不会自动删除文件。
- 将模型设置、分析缓存与移动历史存到系统的应用数据目录。

## 环境要求

1. Node.js 20 或更高版本。
2. Rust 工具链（通过 [rustup](https://rustup.rs/) 安装）及对应平台的 Tauri 构建依赖。
3. 已启动的本机 Ollama 服务，且安装了视觉模型，例如：

```powershell
ollama pull qwen2.5vl:3b
ollama serve
```

## 启动

```powershell
npm install
npm run tauri dev
```

首次打开后，先在“设置”中点击“重新读取模型”确认 Ollama 已连接；在“图片整理”中依次选择来源目录和目标根目录。应用会始终先显示整理预览，只有确认后才会移动文件。

## 构建安装包

```powershell
npm run tauri build
```

请在目标操作系统上分别构建 Windows、macOS、Linux 安装包。

## 验证

```powershell
npm run build
cargo test --manifest-path src-tauri/Cargo.toml
```

第二条命令需要已安装 Rust/Cargo。
