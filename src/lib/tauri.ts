import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  ApiKeyStatus,
  ConvertProgressEvent,
  ConvertRequest,
  ConvertResponse,
  InputEstimate,
  SystemColors
} from './types';

const CONVERT_PROGRESS_EVENT = 'baegun://convert-progress';

export class TauriService {
  static async convertBook(request: ConvertRequest): Promise<ConvertResponse> {
    return await invoke('convert_book', { request });
  }

  static async convertPdf(request: ConvertRequest): Promise<ConvertResponse> {
    return await invoke('convert_pdf', { request });
  }

  static async listenConvertProgress(
    handler: (payload: ConvertProgressEvent) => void
  ): Promise<UnlistenFn> {
    return await listen<ConvertProgressEvent>(CONVERT_PROGRESS_EVENT, (event) => {
      handler(event.payload);
    });
  }

  static async apiKeyStatus(): Promise<ApiKeyStatus> {
    return await invoke('api_key_status');
  }

  static async storeApiKey(key: string): Promise<ApiKeyStatus> {
    return await invoke('store_api_key', { key });
  }

  static async clearApiKey(): Promise<ApiKeyStatus> {
    return await invoke('clear_api_key');
  }

  static async estimateInputs(paths: string[]): Promise<InputEstimate[]> {
    return await invoke('estimate_inputs', { paths });
  }

    static async cancelConversion(): Promise<boolean> {
    return await invoke('cancel_conversion');
  }

  static async isDirectory(path: string): Promise<boolean> {
    return await invoke('is_directory', { path });
  }

  static async listBooks(directory: string): Promise<string[]> {
    return await invoke('list_books', { directory });
  }

  static async getSystemColors(): Promise<SystemColors> {
    return await invoke('get_system_colors');
  }

  static async openOutputFolder(path: string): Promise<void> {
    return await invoke('open_output_folder', { path });
  }
}
