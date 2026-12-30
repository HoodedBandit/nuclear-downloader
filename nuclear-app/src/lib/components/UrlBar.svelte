<script lang="ts">
  import Icon from './Icon.svelte';
  import type { RuntimeWorkflowState } from '$lib/runtime-workflow';

  let {
    urlInput = $bindable(),
    readingLink,
    playlistLoading,
    maintenanceActive,
    canAcceptLink,
    waitingFor,
    chooseFolder,
    folderError,
    urlError,
    runtimeState,
    handleUrlSubmit,
    cancelInspection
  }: {
    urlInput: string;
    readingLink: boolean;
    playlistLoading: boolean;
    maintenanceActive: boolean;
    canAcceptLink: boolean;
    waitingFor: 'startup' | 'folder' | null;
    chooseFolder: () => Promise<void>;
    folderError: boolean;
    urlError: string;
    runtimeState: RuntimeWorkflowState;
    handleUrlSubmit: (event: SubmitEvent) => void;
    cancelInspection: () => void | Promise<void>;
  } = $props();
</script>

<form class="url-bar" autocomplete="off" onsubmit={handleUrlSubmit}>
  <label class="sr-only" for="video-url">Video or playlist URL</label>
  <div class="url-input-wrap">
    <Icon name="link" size={22} />
    <!-- The sole primary entry on launch must retain focus through SvelteKit navigation. -->
    <!-- svelte-ignore a11y_autofocus -->
    <input
      autofocus
      id="video-url"
      type="text"
      name="nuclear-source-url"
      placeholder="Paste a video or playlist link"
      bind:value={urlInput}
      autocomplete="off"
      autocapitalize="none"
      spellcheck={false}
      inputmode="url"
      aria-autocomplete="none"
      disabled={playlistLoading || maintenanceActive}
      class:input-error={Boolean(urlError)}
      aria-describedby={urlError ? 'url-error' : undefined}
    />
  </div>
  {#if waitingFor === 'folder' && folderError}
    <button type="button" class="primary" onclick={chooseFolder}>Choose folder</button>
  {:else}
    <button
      type="submit"
      class="primary"
      aria-live="polite"
      disabled={!canAcceptLink || playlistLoading}
    >
      {#if !readingLink && !playlistLoading}<Icon name="plus" size={17} />{/if}{waitingFor ===
      'startup'
        ? 'Starting…'
        : waitingFor === 'folder'
          ? 'Waiting…'
          : readingLink
            ? 'Reading link…'
            : playlistLoading
              ? 'Adding…'
              : 'Add link'}
    </button>
  {/if}
  {#if readingLink}
    <button type="button" onclick={cancelInspection}>Cancel</button>
  {/if}
  {#if urlError}<span id="url-error" class="sr-only"
      >Check Settings for details about this link.</span
    >{/if}
  {#if runtimeState.updateRunning}
    <span class="muted" role="status" aria-live="polite"> Updating download tools… </span>
  {/if}
</form>
