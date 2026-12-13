<script lang="ts">
  import { supportedBrowsers } from '$lib/frontend-types';
  import {
    getPathBasename,
    type SettingsDiagnosticsState
  } from '$lib/settings-diagnostics-workflow';
  let {
    state,
    browseCookies,
    browseConfig
  }: {
    state: SettingsDiagnosticsState;
    browseCookies: () => void | Promise<void>;
    browseConfig: () => void | Promise<void>;
  } = $props();
</script>

<section class="advanced-settings">
  <div class="setting cookie-setting">
    <label>
      <input
        type="checkbox"
        bind:checked={state.useCookies}
        onchange={() => (state.cookiesChosen = true)}
      />
      Use cookies for sign-in
    </label>
    {#if state.useCookies}
      <select
        id="cookie-mode"
        aria-label="Cookie source"
        bind:value={state.cookieMode}
        onchange={() => (state.cookiesChosen = true)}
        class="cookie-mode-select"
      >
        <option value="browser">From Browser</option>
        <option value="file">From File</option>
      </select>
      {#if state.cookieMode === 'browser'}
        <label for="cookie-browser">Signed-in browser</label>
        <select
          id="cookie-browser"
          bind:value={state.cookieBrowser}
          onchange={() => (state.cookiesChosen = true)}
        >
          {#each supportedBrowsers as b (b)}
            <option value={b}>{b.charAt(0).toUpperCase() + b.slice(1)}</option>
          {/each}
        </select>
        <p class="cookie-hint">
          Choose the browser where you are signed in. Pasting a link does not select its browser.
        </p>
        {#if state.cookieBrowser !== 'firefox'}
          <span class="cookie-warn"
            >Windows may prevent cookie import from this browser. For decryption errors, use Firefox
            or a cookies.txt file; closing the browser does not fix decryption.</span
          >
        {:else}
          <span class="cookie-hint"
            >If the cookie database is locked, close Firefox completely and retry.</span
          >
        {/if}
      {:else}
        <button
          class="cookie-browse"
          title={getPathBasename(state.cookieFilePath)}
          onclick={browseCookies}
        >
          {state.cookieFilePath ? getPathBasename(state.cookieFilePath) : 'Select cookies.txt'}
        </button>
        <span class="cookie-hint"
          >Choose a Netscape-format cookies.txt export from your signed-in browser. Keep this file
          private.</span
        >
      {/if}
    {:else}
      <p class="cookie-hint">
        Cookies are off for new links. Saved items keep their own access settings.
      </p>
    {/if}
  </div>
  <p class="cookie-hint">
    Changing access applies to new links and retries. Existing ready items keep their saved
    settings.
  </p>
  <div class="setting advanced-config">
    <label for="compat-config">Compat Config</label>
    <button
      id="compat-config"
      class="cookie-browse"
      title={getPathBasename(state.compatConfigPath)}
      onclick={browseConfig}
    >
      {state.compatConfigPath ? getPathBasename(state.compatConfigPath) : 'None'}
    </button>
    {#if state.compatConfigPath}
      <button
        class="small"
        onclick={() => {
          state.compatConfigPath = '';
          state.compatChosen = true;
        }}>Clear</button
      >
    {/if}
  </div>
  {#if state.accessError}<p class="error-text" role="alert">{state.accessError}</p>{/if}
</section>
