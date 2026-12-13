<script lang="ts">
  import { onMount } from 'svelte';
  import type { QueueItem } from '$lib/frontend-types';
  import { bitsPerSecond } from '$lib/pulse';
  import Icon from './Icon.svelte';
  let { items }: { items: QueueItem[] } = $props();
  const downloading = $derived(items.filter((x) => x.status === 'downloading'));
  const rate = $derived(downloading.reduce((sum, x) => sum + bitsPerSecond(x.speed), 0) / 8e6);
  let values = $state<number[]>(Array(60).fill(0));
  onMount(() => {
    const timer = setInterval(() => {
      if (rate || values.some(Boolean)) values = [...values.slice(1), rate];
    }, 1000);
    return () => clearInterval(timer);
  });
  const path = $derived.by(() => {
    const points = [...values, rate];
    const high = Math.max(0.01, ...points);
    return points
      .map((v, i) => `${i ? 'L' : 'M'}${i * 12} ${(64 - (57 * v) / high).toFixed(2)}`)
      .join(' ');
  });
</script>

<section class="pulse-meter" aria-label="Transfer activity">
  <div class="speed">
    <span><Icon name="pulse" size={16} />Transfer speed</span><strong
      >{rate.toFixed(rate > 0 && rate < 1 ? 2 : 1)}<small> MB/s</small></strong
    >
  </div>
  <div class="scope" aria-hidden="true">
    <svg viewBox="0 0 720 70" preserveAspectRatio="none">
      <defs
        ><linearGradient id="graph-fill" x2="0" y2="1"
          ><stop stop-color="currentColor" stop-opacity=".32" /><stop
            offset="1"
            stop-color="currentColor"
            stop-opacity="0"
          /></linearGradient
        ></defs
      >
      {#each [7, 26, 45, 64] as y (y)}<path
          d={`M0 ${y}H720`}
          stroke="currentColor"
          stroke-dasharray="2 5"
          opacity=".19"
        />{/each}
      <path d={path + 'V70H0Z'} fill="url(#graph-fill)" /><path
        d={path}
        fill="none"
        stroke="currentColor"
        stroke-linejoin="round"
        stroke-width="1.9"
        vector-effect="non-scaling-stroke"
      />
    </svg>
    <div><span>−60s</span><span>−45s</span><span>−30s</span><span>−15s</span><span>Now</span></div>
  </div>
  <div class="tallies">
    <span>Downloading <b>{downloading.length}</b></span><span
      >Ready <b>{items.filter((x) => x.status === 'ready').length}</b></span
    ><span
      >Finished <b>{items.filter((x) => x.status === 'completed').length} / {items.length}</b></span
    >
  </div>
</section>
