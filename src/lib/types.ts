export type JobStatus = 'pending' | 'running' | 'done' | 'error';

export interface JobMetadata {
  title: string;
  author: string;
  language: string;
  publisher: string;
}

export interface ConversionJob {
  id: string;
  path: string;
  status: JobStatus;
  outputPath?: string;
  message?: string;
  result?: ConvertResponse;
  metadata?: JobMetadata;
  request?: ConvertRequest;
}

export interface ConvertRequest {
  input_path: string;
  output_path?: string | null;
  api_key?: string | null;
  model?: string;
  pages?: string | null;
  preview?: boolean;
  title?: string | null;
  author?: string | null;
  language?: string;
  publisher?: string | null;
  table_format?: 'html' | 'markdown';
  extract_header?: boolean;
  extract_footer?: boolean;
  include_images?: boolean;
  comic_mode?: boolean;
  no_cache?: boolean;
  validate?: boolean;
  fail_on_warn?: boolean;
  quiet?: boolean;
  verbose?: boolean;
  cache_only?: boolean;
}

export interface ApiKeyStatus {
  stored: boolean;
  environment: boolean;
  configured: boolean;
}

export interface InputEstimate {
  path: string;
  kind: 'pdf' | 'cbz' | 'other';
  pages: number | null;
  estimated_cost_usd: number | null;
}

export interface ConvertResponse {
  output_path: string;
  pages_processed: number;
  chapters: number;
  images: number;
  cache_hit: boolean;
  warnings: string[];
  validation_warnings: number;
  validation_errors: number;
  title: string;
  author: string | null;
  language: string;
  publisher: string | null;
}

export type ConvertStage =
  | 'reading_input'
  | 'ocr'
  | 'normalize'
  | 'package_epub'
  | 'validate'
  | 'complete';

export interface ConvertProgressEvent {
  input_path: string;
  output_path: string;
  stage: ConvertStage;
  step: number;
  total_steps: number;
  message: string;
  cache_hit?: boolean | null;
}

export interface SystemColors {
  accent_color: string | null;
  accent_text_color: string | null;
  highlight_color: string | null;
  highlight_text_color: string | null;
}
