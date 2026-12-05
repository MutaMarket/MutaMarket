<script lang="ts">
  // The fitting simulator's item picker (no legacy counterpart): a
  // field that asks /api/fitting/types for what a slot takes while the
  // pilot types, and hands the picked type back.
  import GameImage from '#lib/components/game-image.svelte';
  import { Input } from '#lib/components/ui/input/index.ts';
  import { SEARCH_MIN_LENGTH, searchTypes, type SearchKind, type TypeRef } from '#lib/fitting.ts';
  import { t } from '#lib/i18n.svelte.ts';

  /** How long the field waits for more typing before it asks, in ms. */
  const SEARCH_DELAY = 200;

  let {
    kind,
    label,
    onpick,
    oncancel,
    autofocus = false,
  }: {
    kind: SearchKind;
    /** Accessible name and placeholder. */
    label: string;
    onpick: (type: TypeRef) => void;
    /** Escape, for a field opened in place of a slot. */
    oncancel?: () => void;
    autofocus?: boolean;
  } = $props();

  let query = $state('');
  let results = $state<TypeRef[]>([]);
  let searched = $state(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  // Answers can come back out of order; only the latest one counts.
  let latest = 0;

  function oninput(value: string) {
    query = value;
    clearTimeout(timer);
    const request = ++latest;
    if (value.trim().length < SEARCH_MIN_LENGTH) {
      results = [];
      searched = false;
      return;
    }
    timer = setTimeout(async () => {
      const found = await searchTypes(kind, value);
      if (request === latest) {
        results = found;
        searched = true;
      }
    }, SEARCH_DELAY);
  }

  function pick(type: TypeRef) {
    query = '';
    results = [];
    searched = false;
    onpick(type);
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      oncancel?.();
    } else if (event.key === 'Enter' && results.length > 0) {
      pick(results[0]);
    }
  }
</script>

<div class="relative">
  <!-- svelte-ignore a11y_autofocus -->
  <Input
    type="search"
    aria-label={label}
    placeholder={label}
    value={query}
    {autofocus}
    class="h-8 text-xs"
    oninput={(event) => oninput(event.currentTarget.value)}
    {onkeydown}
  />
  {#if results.length > 0}
    <ul
      class="absolute z-20 mt-1 max-h-64 w-full overflow-y-auto rounded-lg border border-border bg-popover p-1 shadow-lg"
    >
      {#each results as type (type.id)}
        <li>
          <button
            type="button"
            class="flex w-full cursor-pointer items-center gap-2 rounded px-2 py-1 text-left text-xs hover:bg-muted"
            onclick={() => pick(type)}
          >
            <GameImage
              src="https://images.evetech.net/types/{type.id}/icon?size=32"
              alt=""
              class="size-5 shrink-0"
            />
            <span class="truncate">{type.name}</span>
          </button>
        </li>
      {/each}
    </ul>
  {:else if searched}
    <p class="mt-1 px-2 text-xs text-muted-foreground">{t('fitting.search.nothing')}</p>
  {/if}
</div>
