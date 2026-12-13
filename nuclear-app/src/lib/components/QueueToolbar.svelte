<script lang="ts">
  import Icon from './Icon.svelte';
  let {
    summary,
    canStartDownloads,
    downloadAll,
    downloadSelected,
    removeSelected,
    clearCompleted,
    cancelAll,
    selectAll,
    selectionState,
    selectedCount
  }: {
    summary: {
      hasReady: boolean;
      hasSelectedReady: boolean;
      hasSelected: boolean;
      hasCompleted: boolean;
      hasActive: boolean;
    };
    canStartDownloads: boolean;
    downloadAll: () => void;
    downloadSelected: () => void;
    removeSelected: () => void;
    clearCompleted: () => void;
    cancelAll: () => void;
    selectAll: () => void;
    selectionState: 'none' | 'some' | 'all';
    selectedCount: number;
  } = $props();
</script>

<section class="actions" aria-label="Queue actions">
  <div class="queue-toolbar">
    <div class="queue-heading">
      <h2>Queue</h2>
      <button
        class="text-button"
        aria-pressed={selectionState === 'some' ? 'mixed' : selectionState === 'all'}
        onclick={selectAll}>{selectionState === 'all' ? 'Deselect all' : 'Select all'}</button
      >{#if selectedCount}<span class="selected-count">{selectedCount} selected</span>{/if}
    </div>
    <div class="queue-toolbar-actions">
      {#if summary.hasSelected}<button
          class="icon-button"
          title="Remove selected"
          aria-label="Remove selected"
          onclick={removeSelected}><Icon name="trash" size={18} /></button
        >{/if}
      <div class="direct-actions">
        <button
          disabled={!summary.hasCompleted}
          onclick={clearCompleted}
          title="Clear completed"
          aria-label="Clear completed"
          ><Icon name="check" size={16} /><span>Clear completed</span></button
        >
        {#if summary.hasActive}<button
            onclick={cancelAll}
            title="Cancel all downloads"
            aria-label="Cancel all downloads"
            ><Icon name="stop" size={16} /><span>Cancel all</span></button
          >{/if}
      </div>
      <button
        class="primary"
        onclick={summary.hasSelected ? downloadSelected : downloadAll}
        disabled={!canStartDownloads ||
          (summary.hasSelected ? !summary.hasSelectedReady : !summary.hasReady)}
        ><Icon name="download" size={19} />{summary.hasSelected
          ? 'Download selected'
          : 'Download queued'}</button
      >
    </div>
  </div>
</section>
