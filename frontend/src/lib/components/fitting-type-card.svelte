<script lang="ts">
  // A market module or rig in one of the fitting solver's sets (no
  // legacy counterpart), framed like the market's module card: the same
  // header with the meta group's accent line, and the price where a
  // module card has its contract row. It fills its grid cell, so it
  // stands as tall as the abyssal cards beside it.
  import GameImage from '#lib/components/game-image.svelte';
  import { metaGroupKey } from '#lib/attributes.ts';
  import type { Pick } from '#lib/fitting.ts';
  import { toIskCompact } from '#lib/format-number.ts';
  import { t } from '#lib/i18n.svelte.ts';

  let { pick, count }: { pick: Pick; count: number } = $props();

  const tier = $derived(metaGroupKey(pick.meta_group_id));
  // The accent lines of module-card.svelte.
  const headerBorder = $derived(
    {
      t2: 'border-b-orange-500',
      storyline: 'border-b-green-300',
      faction: 'border-b-green-500',
      officer: 'border-b-purple-500',
      deadspace: 'border-b-blue-500',
    }[tier] ?? 'border-b-gray-500',
  );
</script>

<div
  class="grid h-full grid-rows-[auto_1fr_auto] overflow-hidden rounded-lg border border-border"
  data-testid="fitting-type-card"
>
  <div
    class="grid h-[50px] grid-cols-[36px_1fr] content-center items-center gap-x-2 border-b-2 bg-card-1 p-2 {headerBorder}"
  >
    <GameImage
      src="https://images.evetech.net/types/{pick.type.id}/icon?size=64"
      alt=""
      class="row-span-2 size-8 rounded-lg"
    />
    <span class="col-start-2 row-start-1 truncate text-sm text-foreground">{pick.type.name}</span>
    <span class="col-start-2 row-start-2 mt-1 truncate text-xs text-muted-foreground">
      {t(`fitting.solver.tierNames.${tier}`)}
    </span>
  </div>
  <div class="grid min-h-24 place-items-center bg-card-2 p-4">
    <div class="flex items-center gap-3">
      <GameImage
        src="https://images.evetech.net/types/{pick.type.id}/icon?size=64"
        alt=""
        class="size-14"
      />
      <span class="text-2xl font-semibold text-muted-foreground tabular-nums">x{count}</span>
    </div>
  </div>
  <div class="grid h-[50px] content-center bg-card px-2 text-right">
    {#if pick.price === null}
      <span class="text-sm text-muted-foreground">{t('fitting.results.noPrice')}</span>
    {:else}
      <span>{toIskCompact(pick.price * count)}</span>
      {#if count > 1}
        <span class="text-sm leading-4 text-muted-foreground">
          {t('fitting.results.each', { price: toIskCompact(pick.price) })}
        </span>
      {/if}
    {/if}
  </div>
</div>
