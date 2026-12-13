<script lang="ts">
  import type { QueueItem } from '$lib/frontend-types';
  import { videoFormats, audioFormats } from '$lib/frontend-types';
  import type { OutputEdit } from '$lib/ipc-client';
  import { qualityOptions } from '$lib/pulse';
  import { getPathBasename } from '$lib/settings-diagnostics-workflow';
  import Icon from './Icon.svelte';
  let {
    items,
    save,
    folder,
    busy
  }: { items: QueueItem[]; save: (change: OutputEdit) => void; folder: () => void; busy: boolean } =
    $props();
  const opts = $derived(qualityOptions(items));
  const format = $derived(
    items.every((x) => x.format === items[0].format) ? items[0]?.format : null
  );
  const quality = $derived(
    items.every((x) => x.quality === items[0].quality) ? items[0]?.quality : null
  );
  const silent = $derived(items.some((x) => x.hasAudio === false));
  const dir = $derived(
    items.every((x) => x.outputDir === items[0].outputDir) ? items[0]?.outputDir : null
  );
  function custom(input: HTMLInputElement) {
    const v = input.value.trim();
    input.setCustomValidity('');
    if (!v) {
      input.value = quality && !opts.values.includes(quality) ? quality.slice(0, -1) : '';
      return;
    }
    if (!/^\d{3,4}$/.test(v) || Number(v) < opts.minimum) {
      input.setCustomValidity(`Use a height between ${opts.minimum} and 9999 pixels.`);
      input.reportValidity();
      return;
    }
    if (v + 'p' !== quality) save({ quality: v + 'p' });
  }
</script>

<div class="output-strip" role="group" aria-label="Output options">
  <div class="choices">
    <div class="format-line">
      {#each [videoFormats, audioFormats] as group, index (index)}
        <div class="family">
          <span><Icon name={index ? 'music' : 'video'} size={16} />{index ? 'Audio' : 'Video'}</span
          >
          {#each group as f (f)}
            <button
              disabled={Boolean(index && silent) || busy}
              title={index && silent ? 'Selection contains a video without audio' : undefined}
              aria-pressed={format === f}
              onclick={() => save({ format: f })}
              >{f === 'webm' ? 'WebM' : f === 'opus' ? 'Opus' : f.toUpperCase()}</button
            >
          {/each}
        </div>
      {/each}
    </div>
    {#if opts.video}
      <div class="family quality-line">
        <span><Icon name="system" size={16} />{items.length > 1 ? 'Limit' : 'Quality'}</span>
        {#each opts.values as q (q)}
          <button
            title={q === 'best' ? 'Best available' : 'Up to ' + q}
            disabled={busy || parseInt(q) < opts.minimum}
            aria-pressed={quality === q}
            onclick={() => save({ quality: q })}
            >{q === 'best' ? 'Best' : q === '2160p' ? '4K' : q === '4320p' ? '8K' : q}</button
          >
        {/each}
        {#if opts.missingHeight}
          <small class="height-hint"
            >{items.length > 1
              ? 'Some sources don’t report a resolution.'
              : 'This source doesn’t report a resolution.'}</small
          >
        {:else}<label class="custom-height"
            ><input
              type="text"
              inputmode="numeric"
              maxlength="4"
              aria-label="Custom height limit"
              title="Custom maximum video height in pixels"
              placeholder="Custom"
              value={quality && !opts.values.includes(quality) ? quality.slice(0, -1) : ''}
              disabled={busy}
              oninput={(event) => event.currentTarget.setCustomValidity('')}
              onchange={(event) => custom(event.currentTarget)}
              onkeydown={(event) => {
                if (event.key === 'Enter') event.currentTarget.blur();
                if (event.key === 'Escape') {
                  event.currentTarget.value = '';
                  event.currentTarget.blur();
                }
              }}
            />p</label
          >{/if}
      </div>
    {:else}<span class="sound-info"
        ><Icon name="music" size={15} />{items.some((x) => videoFormats.some((f) => f === x.format))
          ? 'Mixed formats · Choose a video format to set a shared resolution'
          : 'Audio only · Automatic quality'}</span
      >{/if}
  </div>
  <div class="output-tools">
    <button disabled={busy} onclick={() => save('duplicate')}
      ><Icon name="copy" size={16} />{items.length > 1 ? 'Add outputs' : 'Add output'}</button
    >
    <button
      disabled={busy}
      class="output-folder"
      onclick={folder}
      aria-label="Change folder for these outputs"
      title={dir || 'Choose folder'}
      ><Icon name="folder" size={15} /><span>{dir ? getPathBasename(dir) : 'Set folder'}</span
      ></button
    >
  </div>
</div>
