<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { open } from '@tauri-apps/plugin-dialog'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { api } from './api'
import type { AppSettings, BatchOperation, DuplicateMatch, ImageRecord, OrganizePlanItem, VideoRecord } from './types'

type Page = 'organize' | 'videos' | 'duplicates' | 'history' | 'settings'
type Progress = { current: number; total: number; file: string; status: string }
type ScanProgress = { processed: number; found: number; file: string; status: string }
type AnalysisMode = 'idle' | 'running' | 'pausing' | 'paused' | 'cancelling'
type AnalysisRecordUpdate = { record: ImageRecord; current: number; total: number }
type AnalysisFinished = { records: ImageRecord[]; cancelled: boolean; error: string | null }

const page = ref<Page>('organize')
const sourceRoot = ref('')
const targetRoot = ref('')
const records = ref<ImageRecord[]>([])
const videoRoot = ref('')
const videoRecords = ref<VideoRecord[]>([])
const videoPreviews = ref<Record<string, string>>({})
const videoPlans = ref<OrganizePlanItem[]>([])
const videoProgress = ref<Progress | null>(null)
const previews = ref<Record<string, string>>({})
const previewLimit = ref(30)
const plans = ref<OrganizePlanItem[]>([])
const models = ref<string[]>([])
const defaultCategories = ref<string[]>([])
const history = ref<BatchOperation[]>([])
const leftRoot = ref('')
const rightRoot = ref('')
const duplicates = ref<DuplicateMatch[]>([])
const progress = ref<Progress | null>(null)
const scanProgress = ref<ScanProgress | null>(null)
const error = ref('')
const message = ref('')
const settingsMessage = ref('')
const working = ref(false)
const analysisMode = ref<AnalysisMode>('idle')
const settings = reactive<AppSettings>({
  ollama_url: 'http://127.0.0.1:11434',
  model: 'qwen2.5vl:3b',
  categories: [],
  analysis_max_side: 800,
  duplicate_threshold: 90
})
let removeProgressListener: UnlistenFn | undefined
let removeRecordListener: UnlistenFn | undefined
let removeScanListener: UnlistenFn | undefined
let removeFinishedListener: UnlistenFn | undefined
let removeVideoProgressListener: UnlistenFn | undefined

const analyzedCount = computed(() => records.value.filter(item => item.analysis).length)
const visibleRecords = computed(() => records.value.slice(0, previewLimit.value))
const selectedPlanCount = computed(() => plans.value.filter(item => item.selected).length)
const selectedPlanTotal = computed(() => plans.value.filter(item => item.selected).length)
const pageTitle = computed(() => ({ organize: '图片整理', videos: '视频识别与重命名', duplicates: '重复检测', history: '历史记录', settings: '设置' })[page.value])
const analyzedVideoCount = computed(() => videoRecords.value.filter(item => item.analysis).length)
const selectedVideoPlanCount = computed(() => videoPlans.value.filter(item => item.selected).length)
const defaultCategorySet = computed(() => new Set(defaultCategories.value))

async function loadPreviews(items: ImageRecord[]) {
  const queue = items.filter(item => previews.value[item.path] === undefined)
  const loadNext = async () => {
    while (queue.length) {
      const item = queue.shift()
      if (!item) return
      try {
        previews.value[item.path] = await api.imagePreview(item.path)
      } catch {
        previews.value[item.path] = ''
      }
    }
  }
  await Promise.all([loadNext(), loadNext()])
}

function clearNotice() {
  error.value = ''
  message.value = ''
}

function navigate(target: Page) {
  if (page.value !== target) settingsMessage.value = ''
  page.value = target
  if (target === 'history') void loadHistory()
}

function showMoreImages() {
  previewLimit.value += 30
  void loadPreviews(visibleRecords.value)
}

type DirectoryTarget = 'source' | 'target' | 'left' | 'right' | 'video'

function setSelectedDirectory(target: DirectoryTarget, value: string) {
  if (target === 'source') sourceRoot.value = value
  if (target === 'target') targetRoot.value = value
  if (target === 'left') leftRoot.value = value
  if (target === 'right') rightRoot.value = value
  if (target === 'video') videoRoot.value = value
}

async function pickDirectory(target: DirectoryTarget) {
  clearNotice()
  const value = await open({
    directory: true,
    multiple: false,
    title: target === 'target' ? '选择输出目录' : '选择要扫描的文件夹'
  })
  if (typeof value !== 'string') return
  await api.authorizeDirectory(value)
  setSelectedDirectory(target, value)
}

async function pickMediaFile(target: Exclude<DirectoryTarget, 'target'>) {
  clearNotice()
  const isVideo = target === 'video'
  const value = await open({
    directory: false,
    multiple: false,
    title: isVideo ? '选择文件夹中的任意视频' : '选择文件夹中的任意图片',
    filters: isVideo
      ? [{ name: '视频文件', extensions: ['mp4', 'mov', 'mkv', 'avi', 'webm', 'm4v', 'wmv', 'flv', 'ts', 'mts', 'm2ts'] }]
      : [{ name: '图片文件', extensions: ['jpg', 'jpeg', 'png', 'webp', 'bmp', 'gif'] }]
  })
  if (typeof value !== 'string') return
  setSelectedDirectory(target, await api.authorizeFileParent(value))
}

function formatDuration(seconds: number) {
  const total = Math.max(0, Math.round(seconds || 0))
  const hours = Math.floor(total / 3600)
  const minutes = Math.floor((total % 3600) / 60)
  const rest = total % 60
  return hours ? `${hours}:${String(minutes).padStart(2, '0')}:${String(rest).padStart(2, '0')}` : `${minutes}:${String(rest).padStart(2, '0')}`
}

async function loadVideoPreviews(items: VideoRecord[]) {
  const queue = items.filter(item => videoPreviews.value[item.path] === undefined)
  const loadNext = async () => {
    while (queue.length) {
      const item = queue.shift()
      if (!item) return
      try { videoPreviews.value[item.path] = await api.videoPreview(item.path, item.duration_seconds) }
      catch { videoPreviews.value[item.path] = '' }
    }
  }
  await Promise.all([loadNext(), loadNext()])
}

async function scanVideos() {
  if (!videoRoot.value || working.value) return
  clearNotice()
  working.value = true
  try {
    videoRecords.value = await api.scanVideos(videoRoot.value)
    videoPreviews.value = {}
    videoPlans.value = []
    void loadVideoPreviews(videoRecords.value)
    message.value = `已找到 ${videoRecords.value.length} 个可处理视频。`
  } catch (cause) { error.value = String(cause) }
  finally { working.value = false }
}

async function analyzeVideos() {
  if (!videoRecords.value.length || working.value) return
  clearNotice()
  working.value = true
  videoProgress.value = { current: 0, total: videoRecords.value.filter(item => !item.analysis).length, file: '', status: '准备分析视频' }
  try {
    videoRecords.value = await api.analyzeVideos(videoRecords.value, { ...settings })
    message.value = `视频分析完成：${analyzedVideoCount.value}/${videoRecords.value.length}。`
  } catch (cause) { error.value = String(cause) }
  finally { working.value = false; videoProgress.value = null }
}

async function createVideoRenamePlan() {
  clearNotice()
  try {
    videoPlans.value = await api.buildVideoRenamePlan(videoRecords.value)
    message.value = `已生成 ${videoPlans.value.length} 条原目录重命名预览；确认前不会修改文件。`
  } catch (cause) { error.value = String(cause) }
}

async function executeVideoRename() {
  if (!selectedVideoPlanCount.value || !window.confirm(`将在原目录重命名 ${selectedVideoPlanCount.value} 个视频，是否继续？`)) return
  clearNotice()
  working.value = true
  try {
    const batch = await api.executePlan(videoPlans.value)
    const moved = batch.items.filter(item => item.moved).length
    message.value = `已重命名 ${moved} 个视频；可在“历史记录”中撤销。`
    videoPlans.value = []
    await loadHistory()
  } catch (cause) { error.value = String(cause) }
  finally { working.value = false }
}

async function scan() {
  if (!sourceRoot.value || working.value) return
  clearNotice()
  working.value = true
  scanProgress.value = { processed: 0, found: 0, file: '', status: '准备扫描' }
  try {
    records.value = await api.scanDirectory(sourceRoot.value)
    previews.value = {}
    previewLimit.value = 30
    void loadPreviews(visibleRecords.value)
    plans.value = []
    message.value = `已找到 ${records.value.length} 张可处理图片。`
  } catch (cause) {
    error.value = String(cause)
  } finally {
    working.value = false
    scanProgress.value = null
  }
}

async function analyze() {
  if (!records.value.length) return
  if (working.value) {
    message.value = '请等待当前扫描或其他操作结束后再开始分析。'
    return
  }
  if (analysisMode.value !== 'idle') {
    message.value = '当前分析任务尚未结束，请先继续或取消。'
    return
  }
  clearNotice()
  const backendStatus = await api.getAnalysisStatus()
  if (backendStatus !== 'idle' && backendStatus !== 'cancelled') {
    analysisMode.value = backendStatus === 'paused' ? 'paused' : 'running'
    progress.value = { current: 0, total: records.value.filter(record => !record.analysis).length, file: '', status: '检测到未结束的后台任务' }
    message.value = '检测到未结束的后台分析任务；可点击“取消”后重新开始。'
    return
  }
  working.value = true
  analysisMode.value = 'running'
  const pending = records.value.filter(record => !record.analysis).length
  progress.value = { current: 0, total: pending, file: '', status: '准备中' }
  try {
    await api.analyzeImages(records.value, { ...settings })
    message.value = '分析任务已在后台启动，正在准备首张图片。'
  } catch (cause) {
    error.value = String(cause)
    analysisMode.value = 'idle'
    working.value = false
    progress.value = null
  }
}

async function pauseAnalysis() {
  if (analysisMode.value !== 'running') return
  await api.pauseAnalysis()
  analysisMode.value = 'pausing'
  message.value = '将在当前图片识别结束后暂停队列。'
}

async function resumeAnalysis() {
  if (analysisMode.value !== 'paused') return
  await api.resumeAnalysis()
  analysisMode.value = 'running'
  message.value = '已继续分析队列。'
}

async function cancelAnalysis() {
  if (analysisMode.value === 'idle' || analysisMode.value === 'cancelling') return
  await api.cancelAnalysis()
  analysisMode.value = 'cancelling'
  message.value = '将在当前图片处理结束后停止队列。'
}

async function createPlan() {
  if (!targetRoot.value && !sourceRoot.value) {
    error.value = '请先选择图片来源目录。'
    return
  }
  clearNotice()
  working.value = true
  try {
    const useDefaultTarget = !targetRoot.value
    if (useDefaultTarget) targetRoot.value = await api.defaultOutputDirectory(sourceRoot.value)
    plans.value = await api.buildPlan(records.value, targetRoot.value, { ...settings })
    message.value = `已生成 ${plans.value.length} 条整理预览${useDefaultTarget ? '；将保存到来源目录中的“已分类”文件夹' : ''}；确认前不会改动原文件。`
  } catch (cause) {
    error.value = String(cause)
  } finally {
    working.value = false
  }
}

async function executePlan() {
  if (!selectedPlanCount.value) return
  if (!window.confirm(`将移动 ${selectedPlanCount.value} 张图片。可在“历史记录”中撤销，是否继续？`)) return
  clearNotice()
  working.value = true
  try {
    const batch = await api.executePlan(plans.value)
    const moved = batch.items.filter(item => item.moved).length
    const failed = batch.items.length - moved
    message.value = `已移动 ${moved} 张图片${failed ? `；${failed} 张未移动` : ''}。`
    await loadHistory()
  } catch (cause) {
    error.value = String(cause)
  } finally {
    working.value = false
  }
}

async function compareDuplicates() {
  if (!leftRoot.value || !rightRoot.value) {
    error.value = '请选择两个待比较的目录。'
    return
  }
  clearNotice()
  working.value = true
  try {
    duplicates.value = await api.compareDuplicates(leftRoot.value, rightRoot.value, settings.duplicate_threshold)
    void loadPreviews(duplicates.value.flatMap(item => [item.left, item.right]))
    message.value = `发现 ${duplicates.value.length} 组重复或近似图片。`
  } catch (cause) {
    error.value = String(cause)
  } finally {
    working.value = false
  }
}

async function loadModels() {
  clearNotice()
  try {
    models.value = await api.listModels(settings.ollama_url)
    if (!models.value.includes(settings.model) && models.value.length) settings.model = models.value[0]
    message.value = `已读取 ${models.value.length} 个本机模型。`
  } catch (cause) {
    error.value = String(cause)
  }
}

async function saveSettings() {
  clearNotice()
  settingsMessage.value = ''
  try {
    settings.categories = settings.categories.map(item => item.trim()).filter(Boolean)
    await api.saveSettings({ ...settings })
    settingsMessage.value = '设置已保存。'
  } catch (cause) {
    error.value = String(cause)
  }
}

function addCategory() {
  let name = '新分类'
  let sequence = 2
  while (settings.categories.includes(name)) name = `新分类${sequence++}`
  settings.categories.push(name)
}

async function loadHistory() {
  history.value = await api.listHistory()
}

async function undo(batch: BatchOperation) {
  if (!window.confirm(`撤销批次中仍可撤销的 ${batch.items.filter(item => item.moved).length} 项？`)) return
  clearNotice()
  working.value = true
  try {
    const result = await api.undoBatch(batch.id)
    const undone = result.items.filter(item => !item.moved).length
    message.value = `撤销完成；当前批次已有 ${undone} 项处于已撤销状态。`
    await loadHistory()
  } catch (cause) {
    error.value = String(cause)
  } finally {
    working.value = false
  }
}

onMounted(async () => {
  try {
    removeProgressListener = await listen<Progress>('analysis-progress', event => {
      progress.value = event.payload
      if (event.payload.status.startsWith('已暂停')) analysisMode.value = 'paused'
    })
    removeRecordListener = await listen<AnalysisRecordUpdate>('analysis-record', event => {
      const index = records.value.findIndex(record => record.path === event.payload.record.path)
      if (index >= 0) records.value[index] = event.payload.record
    })
    removeScanListener = await listen<ScanProgress>('scan-progress', event => {
      scanProgress.value = event.payload
    })
    removeFinishedListener = await listen<AnalysisFinished>('analysis-finished', event => {
      if (event.payload.records.length) records.value = event.payload.records
      const wasCancelled = event.payload.cancelled
      analysisMode.value = 'idle'
      working.value = false
      progress.value = null
      if (event.payload.error) {
        error.value = event.payload.error
      } else if (wasCancelled) {
        message.value = `已取消队列；已保留 ${analyzedCount.value} 张已完成的识别结果。`
      } else {
        message.value = `本轮识别结束：${analyzedCount.value}/${records.value.length} 张图片已获得分类结果。`
      }
    })
    removeVideoProgressListener = await listen<Progress>('video-progress', event => {
      videoProgress.value = event.payload
    })
    const [savedSettings, builtInCategories] = await Promise.all([
      api.getSettings(),
      api.getDefaultCategories()
    ])
    defaultCategories.value = builtInCategories
    Object.assign(settings, savedSettings)
    await loadModels()
    await loadHistory()
    const backendStatus = await api.getAnalysisStatus()
    if (backendStatus !== 'idle' && backendStatus !== 'cancelled') {
      analysisMode.value = backendStatus === 'paused' ? 'paused' : 'running'
      message.value = '检测到上次未结束的后台分析任务；可在分析进度卡中取消后重新开始。'
    }
  } catch (cause) {
    error.value = String(cause)
  }
})

onBeforeUnmount(() => {
  removeProgressListener?.()
  removeRecordListener?.()
  removeScanListener?.()
  removeFinishedListener?.()
  removeVideoProgressListener?.()
})
</script>

<template>
  <main class="shell">
    <aside class="sidebar">
      <div class="brand"><span class="brand-mark">◈</span><span>本地媒体整理</span></div>
      <nav>
        <button :class="{ active: page === 'organize' }" @click="navigate('organize')">▦ 图片整理</button>
        <button :class="{ active: page === 'videos' }" @click="navigate('videos')">▶ 视频整理</button>
        <button :class="{ active: page === 'duplicates' }" @click="navigate('duplicates')">⌘ 重复检测</button>
        <button :class="{ active: page === 'history' }" @click="navigate('history')">↶ 历史记录</button>
        <button :class="{ active: page === 'settings' }" @click="navigate('settings')">⚙ 设置</button>
      </nav>
      <div class="sidebar-foot">只连接本机 Ollama<br><strong>{{ settings.model }}</strong></div>
    </aside>

    <section class="content">
      <header class="topbar">
        <div><p class="eyebrow">LOCAL IMAGE LAB</p><h1>{{ pageTitle }}</h1></div>
        <div class="status-pill" :class="{ running: working }">{{ working ? '任务进行中' : '准备就绪' }}</div>
      </header>

      <div v-if="error" class="notice error">{{ error }}</div>
      <div v-if="message" class="notice success">{{ message }}</div>

      <section v-if="page === 'organize'" class="page-stack">
        <div class="card toolbar-card">
          <div class="path-picker"><label>图片来源目录</label><div class="path-actions"><button class="path" @click="pickDirectory('source')">{{ sourceRoot || '选择图片文件夹' }}</button><button class="secondary locate-button" @click="pickMediaFile('source')">通过图片定位</button></div></div>
          <button class="secondary" :disabled="!sourceRoot || working" @click="scan">扫描图片</button>
          <div class="path-picker"><label>整理目标根目录（可选）</label><button class="path" @click="pickDirectory('target')">{{ targetRoot || '默认：来源目录/已分类' }}</button></div>
          <button class="primary" :disabled="!records.some(record => !record.analysis) || working" @click="analyze">使用 Ollama 分析</button>
        </div>

        <div v-if="scanProgress" class="card scan-card">
          <div><strong>{{ scanProgress.status }}</strong><span>{{ scanProgress.file }}</span></div>
          <span>已检查 {{ scanProgress.processed }} 个候选文件，已加入 {{ scanProgress.found }} 张图片</span>
        </div>

        <div v-if="progress" class="card progress-card">
          <div><strong>{{ progress.status }}</strong><span>{{ progress.file }}</span></div>
          <progress :value="progress.current" :max="progress.total"></progress>
          <span>{{ progress.current }} / {{ progress.total }}</span>
          <div class="analysis-controls">
            <button v-if="analysisMode === 'running'" class="quiet" @click="pauseAnalysis">暂停</button>
            <button v-else-if="analysisMode === 'paused'" class="quiet" @click="resumeAnalysis">继续</button>
            <span v-else-if="analysisMode === 'pausing'" class="control-note">正在暂停…</span>
            <span v-else-if="analysisMode === 'cancelling'" class="control-note">正在取消…</span>
            <button class="quiet cancel" :disabled="analysisMode === 'cancelling'" @click="cancelAnalysis">取消</button>
          </div>
        </div>

        <div class="section-heading"><div><h2>图片库</h2><p>{{ records.length }} 张图片 · 已分析 {{ analyzedCount }} 张 · 当前显示 {{ visibleRecords.length }} 张</p></div><div class="section-actions"><button v-if="visibleRecords.length < records.length" class="secondary" @click="showMoreImages">加载更多</button><button class="secondary" :disabled="!analyzedCount || working" @click="createPlan">生成整理预览</button></div></div>
        <div v-if="!records.length" class="empty">选择来源目录并扫描后，图片会显示在这里。</div>
        <div v-else class="image-grid">
          <article v-for="record in visibleRecords" :key="record.path" class="image-card">
            <img v-if="previews[record.path]" :src="previews[record.path]" :alt="record.name" />
            <div v-else class="image-placeholder">读取预览中…</div>
            <div class="image-info"><strong :title="record.name">{{ record.name }}</strong><span>{{ record.width }} × {{ record.height }} · {{ (record.size_bytes / 1024 / 1024).toFixed(1) }} MB</span>
              <template v-if="record.analysis"><b>{{ record.analysis.category }}</b><p class="analysis-summary" :title="record.analysis.summary">{{ record.analysis.summary }}</p><div class="tags"><i v-for="tag in record.analysis.tags.slice(0, 3)" :key="tag">{{ tag }}</i></div></template>
              <p v-else-if="record.error" class="failed">{{ record.error }}</p><p v-else>等待分析</p>
            </div>
          </article>
        </div>

        <div v-if="plans.length" class="card plan-card">
          <div class="section-heading"><div><h2>整理预览</h2><p>仅按预置分类存放：目标目录/分类/文件名；确认前不会改动原文件。</p></div><button class="primary" :disabled="working || !selectedPlanCount" @click="executePlan">确认移动 {{ selectedPlanTotal }} 张</button></div>
          <div class="plan-table"><div class="plan-row header"><span>执行</span><span>分类</span><span>目标路径</span></div>
            <div v-for="plan in plans" :key="plan.source" class="plan-row"><input v-model="plan.selected" type="checkbox" /><div><b>{{ plan.category }}</b></div><input v-model="plan.target" class="target-input" /></div>
          </div>
        </div>
      </section>

      <section v-else-if="page === 'videos'" class="page-stack">
        <div class="card toolbar-card video-toolbar">
          <div class="path-picker"><label>视频来源目录</label><div class="path-actions"><button class="path" @click="pickDirectory('video')">{{ videoRoot || '选择视频文件夹' }}</button><button class="secondary locate-button" @click="pickMediaFile('video')">通过视频定位</button></div></div>
          <button class="secondary" :disabled="!videoRoot || working" @click="scanVideos">扫描视频</button>
          <button class="primary" :disabled="!videoRecords.some(record => !record.analysis) || working" @click="analyzeVideos">提取关键帧并分析</button>
        </div>

        <div class="card video-note"><strong>本地视频分析流程</strong><span>FFprobe 读取媒体信息 → FFmpeg 均匀抽取 6 帧 → {{ settings.model }} 综合判断内容。原视频不会被转码，重命名前可预览目标名称。</span></div>

        <div v-if="videoProgress" class="card progress-card">
          <div><strong>{{ videoProgress.status }}</strong><span>{{ videoProgress.file }}</span></div>
          <progress :value="videoProgress.current" :max="videoProgress.total"></progress>
          <span>{{ videoProgress.current }} / {{ videoProgress.total }}</span>
        </div>

        <div class="section-heading"><div><h2>视频库</h2><p>{{ videoRecords.length }} 个视频 · 已分析 {{ analyzedVideoCount }} 个</p></div><button class="secondary" :disabled="!analyzedVideoCount || working" @click="createVideoRenamePlan">生成重命名预览</button></div>
        <div v-if="!videoRecords.length" class="empty">选择目录后扫描 MP4、MOV、MKV、AVI、WebM、M4V、WMV、FLV、TS、MTS 或 M2TS 视频。</div>
        <div v-else class="image-grid video-grid">
          <article v-for="record in videoRecords" :key="record.path" class="image-card video-card">
            <img v-if="videoPreviews[record.path]" :src="videoPreviews[record.path]" :alt="record.name" />
            <div v-else class="image-placeholder">等待 FFmpeg 预览</div>
            <div class="image-info"><strong :title="record.name">{{ record.name }}</strong><span>{{ formatDuration(record.duration_seconds) }} · {{ record.width }} × {{ record.height }} · {{ record.codec || '未知编码' }} · {{ (record.size_bytes / 1024 / 1024).toFixed(1) }} MB</span>
              <template v-if="record.analysis"><b>{{ record.analysis.video_type }}</b><p class="analysis-summary" :title="record.analysis.summary">{{ record.analysis.summary }}</p><div class="tags"><i v-for="tag in record.analysis.tags.slice(0, 4)" :key="tag">{{ tag }}</i></div></template>
              <p v-else-if="record.error" class="failed">{{ record.error }}</p><p v-else>等待分析</p>
            </div>
          </article>
        </div>

        <div v-if="videoPlans.length" class="card plan-card">
          <div class="section-heading"><div><h2>视频重命名预览</h2><p>保留原扩展名，只修改原目录中的文件名；冲突时自动追加序号。</p></div><button class="primary" :disabled="working || !selectedVideoPlanCount" @click="executeVideoRename">确认重命名 {{ selectedVideoPlanCount }} 个</button></div>
          <div class="plan-table"><div class="plan-row header"><span>执行</span><span>类型</span><span>新路径</span></div>
            <div v-for="plan in videoPlans" :key="plan.source" class="plan-row"><input v-model="plan.selected" type="checkbox" /><div><b>{{ plan.category }}</b></div><input v-model="plan.target" class="target-input" /></div>
          </div>
        </div>
      </section>

      <section v-else-if="page === 'duplicates'" class="page-stack">
        <div class="card duplicate-controls"><div class="path-picker"><label>目录 A</label><button class="path" @click="pickDirectory('left')">{{ leftRoot || '选择第一个目录' }}</button></div><div class="path-picker"><label>目录 B</label><button class="path" @click="pickDirectory('right')">{{ rightRoot || '选择第二个目录' }}</button></div><label class="threshold">近似阈值 <input v-model.number="settings.duplicate_threshold" type="range" min="50" max="100" /> {{ settings.duplicate_threshold }}%</label><button class="primary" :disabled="working" @click="compareDuplicates">开始比较</button></div>
        <div v-if="!duplicates.length" class="empty">选择两个目录后，将显示完全重复或视觉近似的跨目录图片对。</div>
        <div v-else class="duplicate-list"><article v-for="match in duplicates" :key="`${match.left.path}-${match.right.path}`" class="card duplicate-pair"><img v-if="previews[match.left.path]" :src="previews[match.left.path]" :alt="match.left.name" /><div v-else class="duplicate-placeholder">读取中</div><div><span class="match-score" :class="{ exact: match.exact }">{{ match.exact ? '完全相同' : `${match.similarity}% 相似` }}</span><p>{{ match.left.name }}</p><small>{{ match.left.path }}</small></div><span class="compare-arrow">↔</span><div><p>{{ match.right.name }}</p><small>{{ match.right.path }}</small></div><img v-if="previews[match.right.path]" :src="previews[match.right.path]" :alt="match.right.name" /><div v-else class="duplicate-placeholder">读取中</div></article></div>
      </section>

      <section v-else-if="page === 'history'" class="page-stack">
        <div class="section-heading"><div><h2>操作历史</h2><p>只显示本应用执行过的移动操作。</p></div><button class="secondary" @click="loadHistory">刷新</button></div>
        <div v-if="!history.length" class="empty">尚无可撤销的整理批次。</div>
        <article v-for="batch in history" :key="batch.id" class="card history-card"><div><h3>{{ new Date(batch.created_at).toLocaleString() }}</h3><p>{{ batch.items.filter(item => item.moved).length }} 项仍可撤销，共 {{ batch.items.length }} 项</p></div><button class="secondary" :disabled="!batch.items.some(item => item.moved) || working" @click="undo(batch)">撤销本批次</button><details><summary>查看文件明细</summary><p v-for="item in batch.items" :key="item.target"><span :class="{ failed: item.undo_error }">{{ item.moved ? '已移动' : '已撤销/失败' }}</span> {{ item.source }} → {{ item.target }} {{ item.undo_error ? `（${item.undo_error}）` : '' }}</p></details></article>
      </section>

      <section v-else class="page-stack settings-page">
        <div v-if="settingsMessage" class="notice success settings-notice">{{ settingsMessage }}</div>
        <div class="card settings-card"><h2>Ollama 连接</h2><label>本地服务地址<input v-model="settings.ollama_url" /></label><label>视觉模型<select v-model="settings.model"><option v-for="model in models" :key="model" :value="model">{{ model }}</option><option v-if="!models.includes(settings.model)" :value="settings.model">{{ settings.model }}</option></select></label><button class="secondary" @click="loadModels">重新读取模型</button></div>
        <div class="card settings-card"><h2>性能与相似度</h2><label>分析图片长边（px）<input v-model.number="settings.analysis_max_side" type="number" min="320" max="2048" step="80" /></label><p>默认 800px：保留分类和命名所需信息，同时减轻视觉模型处理时间。</p><label>重复图片相似度阈值<input v-model.number="settings.duplicate_threshold" type="number" min="50" max="100" /></label></div>
        <div class="card settings-card"><h2>分类设置</h2><p>内置分类由程序提供，会自动同步且不可修改或删除；你添加的自定义分类可以修改和删除。</p><div class="category-list"><div v-for="(category, index) in settings.categories" :key="`${category}-${index}`" :class="{ 'built-in-category': defaultCategorySet.has(category) }"><input v-model="settings.categories[index]" :readonly="defaultCategorySet.has(category)" /><span v-if="defaultCategorySet.has(category)" class="category-lock" title="内置分类">内置</span><button v-else class="icon-button" title="删除自定义分类" @click="settings.categories.splice(index, 1)">×</button></div></div><button class="secondary" @click="addCategory">添加自定义分类</button></div>
        <button class="primary save-button" @click="saveSettings">保存全部设置</button>
      </section>
    </section>
  </main>
</template>
