<script lang="ts">
  import Icon from './Icon.svelte';
  import { accessibleDialog } from '$lib/accessible-dialog';
  let { onClose }: { onClose: () => void } = $props();
</script>

<div class="modal-layer">
  <button class="modal-backdrop" aria-label="Close help" onclick={onClose}></button>
  <div
    class="modal help-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="help-title"
    tabindex="-1"
    use:accessibleDialog={{ onClose: onClose }}
  >
    <div class="modal-header">
      <div>
        <h2 id="help-title">A little help</h2>
        <p class="modal-subtitle">From link to file, in a few steps.</p>
      </div>
      <button
        class="icon-button"
        aria-label="Close help"
        data-dialog-initial-focus
        onclick={onClose}><Icon name="close" /></button
      >
    </div>
    <div class="help-body">
      <ol>
        <li>
          <strong>Add a link.</strong>
          <p>
            Paste a video, audio, or playlist link. For playlists, choose the items you want to
            keep.
          </p>
        </li>
        <li>
          <strong>Make it yours.</strong>
          <p>
            Choose defaults for new links in the bottom bar. Click a file title to rename it. Use
            the sliders on a ready row to set its format, maximum video height and folder. Add
            output makes an independent copy in the queue. Check several rows to edit them together.
          </p>
        </li>
        <li>
          <strong>Download.</strong>
          <p>
            Start the queue or select individual items. Stop or retry from the row. Show a finished
            file in its folder.
          </p>
        </li>
      </ol>
      <p class="help-note">
        Settings contains appearance, optional cookies, download tools, updates, and diagnostics.
        Existing files in your destination are preserved.
      </p>
    </div>
  </div>
</div>
