import { tick } from 'svelte';
import { open } from '@tauri-apps/plugin-dialog';
import { invokeCommand as invoke, type OutputEdit } from './ipc-client';
import { pulseOptions, type PulseAppearance } from './pulse';
import type { QueueItem } from './frontend-types';
import type { QueueActionsController, QueueActionState } from './queue-actions';
import type { QueuePresentationController, QueuePresentationState } from './queue-presentation';
import type { AppSessionController } from './app-session';
import { normalizeAppError } from './frontend-errors';

export function createPulseState() {
  return {
    prefs: pulseOptions(),
    appearanceChanged: false,
    savingPulse: false,
    expanded: null as string | null,
    savingOutputs: false
  };
}

interface Dependencies {
  queueActions: QueueActionsController;
  queuePresentation: QueuePresentationController;
  queueState: QueuePresentationState;
  queueActionState: QueueActionState;
  appearanceState: { error: string | null };
  session: AppSessionController;
  searchState: { query: string; open: boolean };
  selectVisible: () => void;
  changeFilter: (filter: 'all') => void;
  toggleSearch: () => void;
  readonly targets: QueueItem[];
  readonly selectedCount: number;
  readonly queueViewport: HTMLElement | null;
  readonly searchInput: HTMLInputElement | null;
}

export class PulseController {
  constructor(
    private state: ReturnType<typeof createPulseState>,
    private deps: Dependencies
  ) {}
  load() {
    void invoke('get_pulse_appearance')
      .then((value) => {
        if (value && this.deps.session.isActive && !this.state.appearanceChanged)
          this.state.prefs = value;
      })
      .catch((err) => {
        if (this.deps.session.isActive) this.deps.appearanceState.error = normalizeAppError(err);
      });
  }
  async chooseAppearance(key: keyof PulseAppearance, value: boolean) {
    if (this.state.savingPulse) return;
    this.state.appearanceChanged = true;
    const previous = this.state.prefs;
    this.state.prefs = { ...this.state.prefs, [key]: value };
    this.state.savingPulse = true;
    try {
      await invoke('set_pulse_appearance', { value: { ...this.state.prefs } });
    } catch (error) {
      this.state.prefs = previous;
      this.deps.appearanceState.error = normalizeAppError(error);
    } finally {
      this.state.savingPulse = false;
    }
  }
  expand(item: QueueItem) {
    const collapse = this.state.expanded === item.id && !this.deps.selectedCount;
    if (this.deps.selectedCount) this.deps.queueState.items.forEach((x) => (x.selected = false));
    this.state.expanded = collapse ? null : item.id;
    if (this.state.expanded)
      void tick().then(() =>
        this.deps.queueViewport?.querySelector('.strip-row')?.scrollIntoView?.({ block: 'nearest' })
      );
  }
  async editOutputs(change: OutputEdit, rows = this.deps.targets) {
    if (this.state.savingOutputs || !rows.length) return;
    this.state.savingOutputs = true;
    const leases =
      change === 'duplicate'
        ? rows.map((x) => this.deps.queuePresentation.retainMetadata(x.url, x, x.selection))
        : [];
    try {
      const ids = await this.deps.queueActions.editOutputs(rows, change);
      if (change !== 'duplicate' || !ids?.length || !this.deps.session.isActive) return;
      if (!ids.every((id) => this.deps.queueState.items.some((x) => x.id === id)))
        await this.deps.session.reload();
      if (!this.deps.session.isActive) return;
      this.deps.searchState.query = '';
      this.deps.changeFilter('all');
      if (ids.length === 1) this.state.expanded = ids[0];
      else {
        const added = new Set(ids);
        for (const x of this.deps.queueState.items) x.selected = added.has(x.id);
      }
      await tick();
      if (this.deps.queueViewport)
        this.deps.queueViewport.scrollTop = this.deps.queueViewport.scrollHeight;
    } catch (err) {
      this.deps.queueActionState.queueActionError = normalizeAppError(err);
    } finally {
      leases.forEach((dispose) => dispose());
      this.state.savingOutputs = false;
    }
  }
  async chooseFolder() {
    const rows = this.deps.targets.slice();
    try {
      const path = await open({ directory: true, multiple: false });
      if (typeof path === 'string' && this.deps.session.isActive)
        await this.editOutputs({ folder: path }, rows);
    } catch (err) {
      this.deps.queueActionState.queueActionError = normalizeAppError(err);
    }
  }
  shortcut(e: KeyboardEvent) {
    if (
      e.defaultPrevented ||
      e.altKey ||
      e.metaKey ||
      e.isComposing ||
      document.querySelector('[aria-modal=true]')
    )
      return;
    if (e.ctrlKey && e.key.toLowerCase() === 'f') {
      if (
        e.target instanceof HTMLElement &&
        e.target.closest('input,select,textarea,[contenteditable]') &&
        e.target.id !== 'video-url'
      )
        return;
      e.preventDefault();
      if (this.deps.searchState.open) this.deps.searchInput?.focus();
      else void this.deps.toggleSearch();
      return;
    }
    if (
      e.target instanceof HTMLElement &&
      e.target.closest('input,select,textarea,[contenteditable]')
    )
      return;
    if (e.ctrlKey && e.key.toLowerCase() === 'a') {
      e.preventDefault();
      this.deps.selectVisible();
    } else if (!e.ctrlKey && e.key === 'n') {
      e.preventDefault();
      document.getElementById('video-url')?.focus();
    } else if (e.key === 'Escape') {
      this.state.expanded = null;
      this.deps.queueState.items.forEach((x) => (x.selected = false));
    }
  }
}
