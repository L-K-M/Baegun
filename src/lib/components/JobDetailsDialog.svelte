<script lang="ts">
  import { onMount } from 'svelte';
  import { Button, ModalDialog } from '@lkmc/system7-ui';
  import type { ConversionJob } from '#lib/types.ts';

  export let job: ConversionJob;
  export let busy = false;
  export let onclose: () => void;
  export let onretry: (id: string) => void;
  export let onopen: (path: string) => void;
  export let onreveal: (path: string) => void;

  let root: HTMLDivElement;

  onMount(() => {
    const dialog = root?.closest('[role="dialog"]');
    dialog?.setAttribute('aria-label', 'Book details');
    return () => dialog?.removeAttribute('aria-label');
  });

  function basename(path: string): string {
    return path.split(/[\\/]/).pop() ?? path;
  }
</script>

<ModalDialog width="460px" onclose={onclose}>
  <div class="job-details" bind:this={root}>
    <h3>Book details</h3>

    <div class="detail-line">
      <div class="detail-label">File</div>
      <div class="detail-value detail-name">{basename(job.path)}</div>
      <div class="detail-path">{job.path}</div>
    </div>

    <div class="detail-line">
      <div class="detail-label">Status</div>
      <div class="detail-value">
        <span class="status status-{job.status}">{job.status}</span>
      </div>
    </div>

    {#if job.outputPath}
      <div class="detail-line">
        <div class="detail-label">Output</div>
        <div class="detail-path">{job.outputPath}</div>
      </div>
    {/if}

    {#if job.message}
      <div class="detail-line">
        <div class="detail-label">{job.status === 'error' ? 'Problem' : 'Details'}</div>
        <div class="detail-message">{job.message}</div>
      </div>
    {/if}

    {#if job.result && job.result.warnings.length > 0}
      <div class="detail-line">
        <div class="detail-label">Warnings</div>
        <ul class="detail-warnings">
          {#each job.result.warnings as warning}
            <li>{warning}</li>
          {/each}
        </ul>
      </div>
    {/if}

    {#if busy && job.status === 'error'}
      <p class="detail-note">Wait for the current run to finish before retrying this book.</p>
    {/if}

    <div class="details-actions">
      <Button onclick={onclose}>Close</Button>
      {#if job.status === 'error'}
        <Button variant="primary" disabled={busy} onclick={() => onretry(job.id)}>Retry</Button>
      {:else if job.status === 'done' && job.outputPath}
        <Button onclick={() => onopen(job.outputPath as string)}>Open Book</Button>
        <Button variant="primary" onclick={() => onreveal(job.outputPath as string)}>Show in Folder</Button>
      {/if}
    </div>
  </div>
</ModalDialog>

<style>
  .job-details {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px;
  }

  h3 {
    margin: 0;
    font-weight: 700;
  }

  .detail-line {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .detail-label {
    font-weight: 700;
  }

  .detail-value,
  .detail-path,
  .detail-message {
    overflow-wrap: anywhere;
  }

  .detail-name {
    font-weight: 700;
  }

  .detail-message {
    white-space: pre-wrap;
  }

  .detail-warnings {
    margin: 0;
    padding-left: 1.2rem;
    overflow-wrap: anywhere;
  }

  .detail-note {
    margin: 0;
    color: #444;
  }

  .status {
    text-transform: uppercase;
    font-weight: 700;
    letter-spacing: 0.05em;
  }

  .status-pending {
    color: #4f4f4f;
  }

  .status-running {
    color: #1e5bb8;
  }

  .status-done {
    color: #1a7a3b;
  }

  .status-error {
    color: #b32020;
  }

  .details-actions {
    display: flex;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 2px;
  }
</style>
