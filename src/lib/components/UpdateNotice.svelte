<script lang="ts">
  import { onMount } from 'svelte';
  import { Button, CloseIcon } from '@lkmc/system7-ui';
  import { checkForUpdate, skipVersion, openReleasePage, type UpdateInfo } from '#lib/updateChecker.ts';

  // The update to surface, or null when up to date / dismissed.
  let update = $state<UpdateInfo | null>(null);

  onMount(async () => {
    update = await checkForUpdate();
  });

  function view() {
    if (update) openReleasePage(update.url);
  }

  function skip() {
    if (update) skipVersion(update.version);
    update = null;
  }

  function dismiss() {
    update = null;
  }
</script>

{#if update}
  <div class="update-notice" role="status" aria-live="polite">
    <p class="message">A new version (<strong>{update.version}</strong>) is available.</p>
    <div class="actions">
      <Button onclick={skip}>Skip This Version</Button>
      <Button variant="primary" onclick={view}>View on GitHub</Button>
      <button class="dismiss" type="button" onclick={dismiss} aria-label="Dismiss this reminder">
        <CloseIcon size={14} />
      </button>
    </div>
  </div>
{/if}

<style>
  /* In-flow alert strip so the reminder never covers the queue controls. */
  .update-notice {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 12px;
    margin: 8px 8px 0;
    padding: 6px 8px;
    background: var(--system7-color-paper, #fff);
    color: var(--system7-color-ink, #000);
    border: 1px solid var(--system7-color-ink, #000);
  }

  .message {
    flex: 1 1 200px;
    margin: 0;
  }

  .actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    margin-left: auto;
  }

  .dismiss {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    padding: 0;
    background: none;
    border: none;
    line-height: 0;
    color: inherit;
    cursor: pointer;
  }

  .dismiss:focus-visible {
    outline: 1px dotted var(--system7-color-focus-ring, var(--system7-color-accent, #000));
    outline-offset: 1px;
  }
</style>
