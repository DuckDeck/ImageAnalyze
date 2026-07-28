export type AnalysisResult = {
  title: string
  suggested_filename: string
  category: string
  tags: string[]
  visible_text: string
  summary: string
  theme: string
  scene: string
  style: string
  confidence: number
  collection?: string
}

export type ImageRecord = {
  path: string
  name: string
  extension: string
  size_bytes: number
  width: number
  height: number
  modified_at: string
  sha256: string
  perceptual_hash: string
  analysis?: AnalysisResult
  error?: string
}

export type OrganizePlanItem = {
  source: string
  target: string
  selected: boolean
  category: string
  resolution_bucket: string
  collection: string
  filename: string
}

export type DuplicateMatch = {
  left: ImageRecord
  right: ImageRecord
  similarity: number
  exact: boolean
}

export type OperationItem = {
  source: string
  target: string
  moved: boolean
  undo_error?: string
}

export type BatchOperation = {
  id: string
  created_at: string
  items: OperationItem[]
}

export type AppSettings = {
  ollama_url: string
  model: string
  categories: string[]
  analysis_max_side: number
  duplicate_threshold: number
}
