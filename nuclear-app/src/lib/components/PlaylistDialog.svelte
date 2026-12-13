<script lang="ts">
  import { accessibleDialog } from '$lib/accessible-dialog';
  import type { PlaylistModal, PlaylistModalEntry } from '$lib/frontend-types';
  import type { SelectionState } from '$lib/queue-logic';
  import { mediaIdentityKey } from '$lib/media-identity';

  interface VisiblePlaylistEntry {
    entry: PlaylistModalEntry;
    index: number;
  }

  interface Props {
    outputs?: import('svelte').Snippet;
    modal: PlaylistModal;
    page: number;
    pageCount: number;
    visibleEntries: VisiblePlaylistEntry[];
    selectionState: SelectionState;
    error: string;
    loading: boolean;
    formatDuration: (seconds: number | null | undefined) => string;
    onClose: () => void;
    onToggleAll: (checked: boolean) => void;
    onToggleEntry: (index: number, checked: boolean) => void;
    onChangePage: (delta: number) => void;
    onAddSelection: () => void | Promise<void>;
  }

  let {
    modal,
    outputs,
    page,
    pageCount,
    visibleEntries,
    selectionState,
    error,
    loading,
    formatDuration,
    onClose,
    onToggleAll,
    onToggleEntry,
    onChangePage,
    onAddSelection
  }: Props = $props();

  let selectAll = $state<HTMLInputElement | null>(null);
  let selectedCount = $derived(modal.entries.filter((entry) => entry.selected).length);

  $effect(() => {
    if (selectAll) selectAll.indeterminate = selectionState === 'some';
  });
</script>

<div class="modal-layer">
  <button type="button" class="modal-backdrop" aria-label="Close playlist picker" onclick={onClose}
  ></button>
  <div
    class="modal playlist-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="playlist-modal-title"
    tabindex="-1"
    use:accessibleDialog={{ onClose, locked: loading }}
  >
    <div class="modal-header">
      <div class="playlist-info">
        <h2 id="playlist-modal-title" title={modal.info.title}>{modal.info.title}</h2>
        {#if modal.info.channel}
          <span class="modal-channel" title={modal.info.channel}>{modal.info.channel}</span>
        {/if}
        <span class="modal-count">
          {modal.info.truncated ? 'Showing first ' : ''}{modal.info.entry_count}
          {modal.info.entry_count === 1 ? 'video' : 'videos'}
        </span>
      </div>
      <button class="small" onclick={onClose} data-dialog-initial-focus
        >Close playlist picker</button
      >
    </div>
    {@render outputs?.()}
    <div class="modal-controls">
      <label class="select-all-label">
        <input
          bind:this={selectAll}
          type="checkbox"
          checked={selectionState === 'all'}
          onchange={(event) => onToggleAll(event.currentTarget.checked)}
          disabled={loading}
        />
        Select All
      </label>
      <span class="muted"> {selectedCount} of {modal.entries.length} selected </span>
    </div>
    <div class="modal-list">
      {#each visibleEntries as row (mediaIdentityKey(row.entry))}
        {@const entry = row.entry}
        <label class="playlist-entry" class:entry-selected={entry.selected}>
          <input
            type="checkbox"
            checked={entry.selected}
            onchange={(event) => onToggleEntry(row.index, event.currentTarget.checked)}
            disabled={loading}
          />
          {#if entry.thumbnail}
            <img
              src={entry.thumbnail}
              alt=""
              class="entry-thumb"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
            />
          {/if}
          <div class="entry-info">
            <span class="entry-title" title={entry.title || entry.id}
              >{entry.title || entry.id}</span
            >
            {#if entry.duration}
              <span class="entry-duration">{formatDuration(entry.duration)}</span>
            {/if}
          </div>
        </label>
      {/each}
    </div>
    {#if pageCount > 1}
      <div class="modal-pagination">
        <button class="small" onclick={() => onChangePage(-1)} disabled={page === 0}
          >Previous</button
        >
        <span class="muted">Page {page + 1} of {pageCount}</span>
        <button class="small" onclick={() => onChangePage(1)} disabled={page >= pageCount - 1}
          >Next</button
        >
      </div>
    {/if}
    {#if error}<p class="error-text" role="alert">{error}</p>{/if}
    <div class="modal-footer">
      <button class="primary" onclick={onAddSelection} disabled={selectedCount === 0 || loading}>
        Add {selectedCount}
        {selectedCount === 1 ? 'Video' : 'Videos'} to Queue
      </button>
      <button onclick={onClose} disabled={loading}>Cancel</button>
    </div>
  </div>
</div>
