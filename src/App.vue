<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import { open } from '@tauri-apps/plugin-dialog'
import { convertFileSrc } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { api } from './api'
import type { AppSettings, BatchOperation, DuplicateMatch, ImageRecord, OrganizePlanItem } from './types'

type Page = 'organize' | 'duplicates' | 'history' | 'settings'
type Progress = { current: number; total: number; file: string; status: string }

const page = ref<Page>('organize')
const sourceRoot = ref('')
const targetRoot = ref('')
const records = ref<ImageRecord[]>([])
const plans = ref<OrganizePlanItem[]>([])
const models = ref<string[]>([])
const history = ref<BatchOperation[]>([])
const leftRoot = ref('')
const rightRoot = ref('')
const duplicates = ref<DuplicateMatch[]>([])
const progress = ref<Progress | null>(null)
const error = ref('')
const message = ref('')
const working = ref(false)
const settings = reactive<AppSettings>({
  ollama_url: 'http://127.0.0.1:11434',
  model: 'qwen2.5vl:3b',
  categories: [],
  analysis_max_side: 800,
  duplicate_threshold: 90
})
let removeProgressListener: UnlistenFn | undefined

const analyzedCount = computed(() => records.value.filter(item => item.analysis).length)
const selectedPlanCount = computed(() => plans.value.filter(item => item.selected).length)
const selectedPlanTotal = computed(() => plans.value.filter(item => item.selected).length)
const pageTitle = computed(() => ({ organize: '图片整理', duplicates: '重复检测', history: '历史记录', settings: '设置' })[page.value])

function imageUrl(path: string) {
  return convertFileSrc(path)
}

function clearNotice() {
  error.value = ''
  message.value = ''
}

async function pickDirectory(target: 'source' | 'target' | 'left' | 'right') {
  clearNotice()
  const value = await open({ directory: true, multiple: false, title: '选择图片目录' })
  if (typeof value !== 'string') return
  await api.authorizeDirectory(value)
  if (target === 'source') sourceRoot.value = value
  if (target === 'target') targetRoot.value = value
  if (target === 'left') leftRoot.value = value
  if (target === 'right') rightRoot.value = value
}

async function scan() {
  if (!sourceRoot.value) return
  clearNotice()
  working.value = true
  try {
    records.value = await api.scanDirectory(sourceRoot.value)
    plans.value = []
    message.value = `已找到 ${records.value.length} 张可处理图片。`
  } catch (cause) {
    error.value = String(cause)
  } finally {
    working.value = false
  }
}

async function analyze() {
  if (!records.value.length) return
  clearNotice()
  working.value = true
  progress.value = { current: 0, total: records.value.length, file: '', status: '准备中' }
  try {
    records.value = await api.analyzeImages(records.value, { ...settings })
    message.value = `识别完成：${analyzedCount.value}/${records.value.length} 张图片已获得分类结果。`
  } catch (cause) {
    error.value = String(cause)
  } finally {
    working.value = false
    progress.value = null
  }
}

async function cancelAnalysis() {
  await api.cancelAnalysis()
  message.value = '将在当前图片处理结束后停止队列。'
}

async function createPlan() {
  if (!targetRoot.value) {
    error.value = '请先选择整理后的目标根目录。'
    return
  }
  clearNotice()
  working.value = true
  try {
    plans.value = await api.buildPlan(records.value, targetRoot.value)
    message.value = `已生成 ${plans.value.length} 条整理预览；确认前不会改动原文件。`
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
  settings.categories = settings.categories.map(item => item.trim()).filter(Boolean)
  await api.saveSettings({ ...settings })
  message.value = '设置已保存。'
}

function addCategory() {
  settings.categories.push('新分类')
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
    Object.assign(settings, await api.getSettings())
    await loadModels()
    await loadHistory()
    removeProgressListener = await listen<Progress>('analysis-progress', event => { progress.value = event.payload })
  } catch (cause) {
    error.value = String(cause)
  }
})

onBeforeUnmount(() => removeProgressListener?.())
</script>

<template>
  <main class="shell">
    <aside class="sidebar">
      <div class="brand"><span class="brand-mark">◈</span><span>本地图片整理</span></div>
      <nav>
        <button :class="{ active: page === 'organize' }" @click="page = 'organize'">▦ 图片整理</button>
        <button :class="{ active: page === 'duplicates' }" @click="page = 'duplicates'">⌘ 重复检测</button>
        <button :class="{ active: page === 'history' }" @click="page = 'history'; loadHistory()">↶ 历史记录</button>
        <button :class="{ active: page === 'settings' }" @click="page = 'settings'">⚙ 设置</button>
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
          <div class="path-picker"><label>图片来源目录</label><button class="path" @click="pickDirectory('source')">{{ sourceRoot || '选择要整理的文件夹' }}</button></div>
          <button class="secondary" :disabled="!sourceRoot || working" @click="scan">扫描图片</button>
          <div class="path-picker"><label>整理目标根目录</label><button class="path" @click="pickDirectory('target')">{{ targetRoot || '选择输出目录' }}</button></div>
          <button class="primary" :disabled="!records.length || working" @click="analyze">使用 Ollama 分析</button>
        </div>

        <div v-if="progress" class="card progress-card">
          <div><strong>{{ progress.status }}</strong><span>{{ progress.file }}</span></div>
          <progress :value="progress.current" :max="progress.total"></progress>
          <span>{{ progress.current }} / {{ progress.total }}</span>
          <button class="quiet" @click="cancelAnalysis">停止队列</button>
        </div>

        <div class="section-heading"><div><h2>图片库</h2><p>{{ records.length }} 张图片 · 已分析 {{ analyzedCount }} 张</p></div><button class="secondary" :disabled="!analyzedCount || working" @click="createPlan">生成整理预览</button></div>
        <div v-if="!records.length" class="empty">选择来源目录并扫描后，图片会显示在这里。</div>
        <div v-else class="image-grid">
          <article v-for="record in records" :key="record.path" class="image-card">
            <img :src="imageUrl(record.path)" :alt="record.name" />
            <div class="image-info"><strong :title="record.name">{{ record.name }}</strong><span>{{ record.width }} × {{ record.height }} · {{ (record.size_bytes / 1024 / 1024).toFixed(1) }} MB</span>
              <template v-if="record.analysis"><b>{{ record.analysis.category }}</b><p>{{ record.analysis.summary }}</p><div class="tags"><i v-for="tag in record.analysis.tags.slice(0, 3)" :key="tag">{{ tag }}</i></div></template>
              <p v-else-if="record.error" class="failed">{{ record.error }}</p><p v-else>等待分析</p>
            </div>
          </article>
        </div>

        <div v-if="plans.length" class="card plan-card">
          <div class="section-heading"><div><h2>整理预览</h2><p>仅在确认后移动文件；可在此直接修改目标路径与集合名称。</p></div><button class="primary" :disabled="working || !selectedPlanCount" @click="executePlan">确认移动 {{ selectedPlanTotal }} 张</button></div>
          <div class="plan-table"><div class="plan-row header"><span>执行</span><span>分类 / 尺寸 / 集合</span><span>目标路径</span></div>
            <div v-for="plan in plans" :key="plan.source" class="plan-row"><input v-model="plan.selected" type="checkbox" /><div><b>{{ plan.category }}</b><small>{{ plan.resolution_bucket }} · <input v-model="plan.collection" class="inline-input" /></small></div><input v-model="plan.target" class="target-input" /></div>
          </div>
        </div>
      </section>

      <section v-else-if="page === 'duplicates'" class="page-stack">
        <div class="card duplicate-controls"><div class="path-picker"><label>目录 A</label><button class="path" @click="pickDirectory('left')">{{ leftRoot || '选择第一个目录' }}</button></div><div class="path-picker"><label>目录 B</label><button class="path" @click="pickDirectory('right')">{{ rightRoot || '选择第二个目录' }}</button></div><label class="threshold">近似阈值 <input v-model.number="settings.duplicate_threshold" type="range" min="50" max="100" /> {{ settings.duplicate_threshold }}%</label><button class="primary" :disabled="working" @click="compareDuplicates">开始比较</button></div>
        <div v-if="!duplicates.length" class="empty">选择两个目录后，将显示完全重复或视觉近似的跨目录图片对。</div>
        <div v-else class="duplicate-list"><article v-for="match in duplicates" :key="`${match.left.path}-${match.right.path}`" class="card duplicate-pair"><img :src="imageUrl(match.left.path)" :alt="match.left.name" /><div><span class="match-score" :class="{ exact: match.exact }">{{ match.exact ? '完全相同' : `${match.similarity}% 相似` }}</span><p>{{ match.left.name }}</p><small>{{ match.left.path }}</small></div><span class="compare-arrow">↔</span><div><p>{{ match.right.name }}</p><small>{{ match.right.path }}</small></div><img :src="imageUrl(match.right.path)" :alt="match.right.name" /></article></div>
      </section>

      <section v-else-if="page === 'history'" class="page-stack">
        <div class="section-heading"><div><h2>操作历史</h2><p>只显示本应用执行过的移动操作。</p></div><button class="secondary" @click="loadHistory">刷新</button></div>
        <div v-if="!history.length" class="empty">尚无可撤销的整理批次。</div>
        <article v-for="batch in history" :key="batch.id" class="card history-card"><div><h3>{{ new Date(batch.created_at).toLocaleString() }}</h3><p>{{ batch.items.filter(item => item.moved).length }} 项仍可撤销，共 {{ batch.items.length }} 项</p></div><button class="secondary" :disabled="!batch.items.some(item => item.moved) || working" @click="undo(batch)">撤销本批次</button><details><summary>查看文件明细</summary><p v-for="item in batch.items" :key="item.target"><span :class="{ failed: item.undo_error }">{{ item.moved ? '已移动' : '已撤销/失败' }}</span> {{ item.source }} → {{ item.target }} {{ item.undo_error ? `（${item.undo_error}）` : '' }}</p></details></article>
      </section>

      <section v-else class="page-stack settings-page">
        <div class="card settings-card"><h2>Ollama 连接</h2><label>本地服务地址<input v-model="settings.ollama_url" /></label><label>视觉模型<select v-model="settings.model"><option v-for="model in models" :key="model" :value="model">{{ model }}</option><option v-if="!models.includes(settings.model)" :value="settings.model">{{ settings.model }}</option></select></label><button class="secondary" @click="loadModels">重新读取模型</button></div>
        <div class="card settings-card"><h2>性能与相似度</h2><label>分析图片长边（px）<input v-model.number="settings.analysis_max_side" type="number" min="320" max="2048" step="80" /></label><p>默认 800px：保留分类和命名所需信息，同时减轻视觉模型处理时间。</p><label>重复图片相似度阈值<input v-model.number="settings.duplicate_threshold" type="number" min="50" max="100" /></label></div>
        <div class="card settings-card"><h2>预置分类</h2><div class="category-list"><div v-for="(_, index) in settings.categories" :key="index"><input v-model="settings.categories[index]" /><button class="icon-button" @click="settings.categories.splice(index, 1)">×</button></div></div><button class="secondary" @click="addCategory">添加分类</button></div>
        <button class="primary save-button" @click="saveSettings">保存全部设置</button>
      </section>
    </section>
  </main>
</template>
