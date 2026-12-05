<script lang="ts" module>
  import type { ModulePageData } from '#lib/types.ts';

  // The same module shows up in several of the solver's sets; it is
  // fetched once. A failed fetch is forgotten, so the next look retries.
  const loaded = new Map<number, Promise<ModulePageData>>();

  function load(id: number): Promise<ModulePageData> {
    let pending = loaded.get(id);
    if (!pending) {
      pending = fetch(`/api/module-page/${id}`).then((response) => {
        if (!response.ok) {
          throw new Error(String(response.status));
        }
        return response.json() as Promise<ModulePageData>;
      });
      pending.catch(() => loaded.delete(id));
      loaded.set(id, pending);
    }
    return pending;
  }
</script>

<script lang="ts">
  // An abyssal module's card, shown in place in the fitting simulator
  // (no legacy counterpart): the module is fetched the first time it is
  // looked at and rendered as the market's own card, so its rolls read
  // the same here as there.
  import ModuleCard from '#lib/components/module-card.svelte';
  import { defaultDisplaySettings } from '#lib/display.ts';
  import { t } from '#lib/i18n.svelte.ts';

  let { moduleId }: { moduleId: number } = $props();

  const loading = $derived(load(moduleId));
</script>

<div class="min-w-0">
  {#await loading}
    <p class="px-2 py-3 text-xs text-muted-foreground">{t('fitting.peek.loading')}</p>
  {:then data}
    <ModuleCard
      module={data.module}
      settings={defaultDisplaySettings()}
      statistics={data.abyssal_type_statistics}
    />
  {:catch}
    <p class="px-2 py-3 text-xs text-destructive">{t('fitting.peek.failed')}</p>
  {/await}
</div>
