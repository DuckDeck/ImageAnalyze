import { invoke } from '@tauri-apps/api/core'
import type { AppSettings, BatchOperation, DuplicateMatch, ImageRecord, OrganizePlanItem } from './types'

export const api = {
  authorizeDirectory: (path: string) => invoke<void>('authorize_directory', { path }),
  scanDirectory: (path: string) => invoke<ImageRecord[]>('scan_directory', { path }),
  getSettings: () => invoke<AppSettings>('get_settings'),
  saveSettings: (settings: AppSettings) => invoke<void>('save_settings', { settings }),
  listModels: (ollamaUrl: string) => invoke<string[]>('list_ollama_models', { ollamaUrl }),
  imagePreview: (path: string) => invoke<string>('image_preview', { path }),
  analyzeImages: (records: ImageRecord[], settings: AppSettings) => invoke<void>('analyze_images', { records, settings }),
  getAnalysisStatus: () => invoke<string>('get_analysis_status'),
  pauseAnalysis: () => invoke<void>('pause_analysis'),
  resumeAnalysis: () => invoke<void>('resume_analysis'),
  cancelAnalysis: () => invoke<void>('cancel_analysis'),
  defaultOutputDirectory: (sourceRoot: string) => invoke<string>('default_output_directory', { sourceRoot }),
  buildPlan: (records: ImageRecord[], targetRoot: string, settings: AppSettings) => invoke<OrganizePlanItem[]>('build_organize_plan', { records, targetRoot, settings }),
  executePlan: (plans: OrganizePlanItem[]) => invoke<BatchOperation>('execute_plan', { plans }),
  listHistory: () => invoke<BatchOperation[]>('list_history'),
  undoBatch: (batchId: string) => invoke<BatchOperation>('undo_batch', { batchId }),
  compareDuplicates: (leftRoot: string, rightRoot: string, threshold: number) =>
    invoke<DuplicateMatch[]>('compare_duplicates', { leftRoot, rightRoot, threshold })
}
