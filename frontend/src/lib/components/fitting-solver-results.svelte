<script lang="ts">
  // The damage solver's sets (no legacy counterpart), as a ladder: the
  // best one first, then cheaper ones, each the best there is at its
  // price. A row says what a set gives and what its last step up costs,
  // and opens to the cards of its modules. While a new search runs the
  // sets of the last one stay, dimmed.
  import ArrowUpToLine from '@lucide/svelte/icons/arrow-up-to-line';
  import Check from '@lucide/svelte/icons/check';
  import ChevronRight from '@lucide/svelte/icons/chevron-right';
  import EyeOff from '@lucide/svelte/icons/eye-off';
  import FittingModulePeek from '#lib/components/fitting-module-peek.svelte';
  import FittingTypeCard from '#lib/components/fitting-type-card.svelte';
  import GameImage from '#lib/components/game-image.svelte';
  import { Button } from '#lib/components/ui/button/index.ts';
  import { copyWithToasts } from '#lib/export.ts';
  import {
    gain,
    ladder,
    showPicks,
    toGain,
    toMillionsOfIsk,
    toResource,
    toStat,
    type Fit,
    type Ignored,
    type Solution,
  } from '#lib/fitting.ts';
  import { toIskCompact } from '#lib/format-number.ts';
  import { t } from '#lib/i18n.svelte.ts';

  let {
    solution,
    searching,
    failure,
    owesBudget,
    fitted,
    onuse,
    onignore,
    onretry,
  }: {
    solution: Solution | null;
    /** The sets shown are not the answer to what is asked by now. */
    searching: boolean;
    /** Why the last search has no answer; empty when it has. */
    failure: string;
    /** Nothing is searched until there is a budget. */
    owesBudget: boolean;
    /** The fit as it stands, as EFT text: tells which set is on it. */
    fitted: string;
    onuse: (fit: Fit) => void;
    onignore: (module: Ignored) => void;
    onretry: () => void;
  } = $props();

  /** The set whose modules are shown, by its place in the list. */
  let expanded = $state<number | null>(null);
  // Another answer has other sets.
  $effect(() => {
    void solution;
    expanded = null;
  });

  const steps = $derived(solution ? ladder(solution) : []);
  const typeIcon = (id: number) => `https://images.evetech.net/types/${id}/icon?size=64`;

  /** The columns, shared by the header and the rows. */
  const COLUMNS =
    'grid-cols-[1rem_4rem_4rem_minmax(0,1fr)] md:grid-cols-[1rem_4.5rem_4rem_7.5rem_6rem_minmax(0,1fr)]';
</script>

<div class="flex min-w-0 flex-col gap-2" aria-live="polite" aria-busy={searching}>
  <div class="flex min-h-5 flex-wrap items-baseline justify-between gap-2">
    <h3 class="hud-label">{t('fitting.results.title')}</h3>
    <p class="text-xs text-muted-foreground">
      {#if searching}
        {t('fitting.solver.solving')}
      {:else if solution}
        {t('fitting.results.summary', {
          candidates: solution.candidates,
          abyssals: solution.abyssals_seen,
        })}
      {/if}
    </p>
  </div>

  {#if owesBudget}
    <p class="rounded-lg bg-card-2 p-4 text-sm text-amber-500">
      {t('fitting.solver.budgetRequired')}
    </p>
  {:else if failure}
    <div class="flex flex-wrap items-center justify-between gap-3 rounded-lg bg-card-2 p-4">
      <p class="text-sm text-destructive" role="alert">{failure}</p>
      <Button variant="outline" size="sm" disabled={searching} onclick={onretry}>
        {t('fitting.results.retry')}
      </Button>
    </div>
  {:else if solution && solution.outcomes.length === 0}
    <p class="rounded-lg bg-card-2 p-4 text-sm text-muted-foreground">
      {t('fitting.results.none')}
    </p>
  {:else if solution}
    <div class="flex flex-col gap-1 transition-opacity {searching ? 'opacity-60' : ''}">
      <div class="hidden gap-3 px-3 md:flex" aria-hidden="true">
        <div class="hud-label grid min-w-0 flex-1 items-end gap-3 {COLUMNS}">
          <span></span>
          <span>{t('fitting.stats.dps')}</span>
          <span>{t('fitting.results.columns.gain')}</span>
          <span class="text-right">{t('fitting.results.columns.price')}</span>
          <span class="text-right" title={t('fitting.results.stepHint')}>
            {t('fitting.results.columns.step')}
          </span>
          <span>{t('fitting.results.columns.modules')}</span>
        </div>
        <span class="w-7"></span>
      </div>
      <ol class="flex flex-col gap-1">
        {#each steps as { outcome, share, perPoint }, index (index)}
          {@const picks = showPicks([...outcome.modules, ...outcome.rigs])}
          {@const more = gain(solution.before.dps, outcome.dps)}
          {@const open = expanded === index}
          {@const on = outcome.eft === fitted}
          <li class="overflow-hidden rounded-lg bg-card-2 {open ? 'ring-1 ring-primary/40' : ''}">
            <div class="flex items-start gap-3 px-3 py-1.5 md:items-center">
              <button
                type="button"
                class="grid min-w-0 flex-1 cursor-pointer items-center gap-x-3 gap-y-1 text-left {COLUMNS}"
                aria-expanded={open}
                aria-label={t('fitting.results.expand', { number: index + 1 })}
                onclick={() => (expanded = open ? null : index)}
              >
                <ChevronRight
                  class="size-3 text-muted-foreground transition-transform {open
                    ? 'rotate-90'
                    : ''}"
                />
                <span class="text-base leading-tight font-semibold tabular-nums">
                  {toStat(outcome.dps)}
                </span>
                <span class="text-xs tabular-nums {more < 0 ? 'text-negative' : 'text-positive'}">
                  {toGain(more)}
                </span>
                <span class="text-right text-sm whitespace-nowrap tabular-nums">
                  {outcome.priced || outcome.price > 0
                    ? toIskCompact(outcome.price)
                    : t('fitting.results.noPrice')}{outcome.priced || outcome.price === 0
                    ? ''
                    : ' +'}
                </span>
                <span
                  class="hidden text-right text-xs text-muted-foreground tabular-nums md:block"
                  title={t('fitting.results.stepHint')}
                >
                  {perPoint === null ? '' : toMillionsOfIsk(perPoint)}
                </span>
                <span
                  class="col-span-full flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 md:col-span-1"
                >
                  {#each picks as { pick, count } (`${pick.type.id}-${pick.module_id}`)}
                    <span
                      class="flex items-center gap-0.5 text-xs text-muted-foreground"
                      title={pick.type.name}
                    >
                      <GameImage
                        src={typeIcon(pick.type.id)}
                        alt={pick.type.name}
                        class="size-6 rounded"
                      />
                      {#if count > 1}x{count}{/if}
                    </span>
                  {/each}
                </span>
              </button>
              <!-- An icon, so no language's words have to fit in the row; they are in the opened set. -->
              <Button
                class="size-7 shrink-0"
                size="icon"
                variant={on ? 'ghost' : 'outline'}
                disabled={searching || on}
                title={on ? t('fitting.results.fitted') : t('fitting.results.use')}
                aria-label={on ? t('fitting.results.fitted') : t('fitting.results.use')}
                onclick={() => onuse(outcome.fit)}
              >
                {#if on}<Check class="text-positive" />{:else}<ArrowUpToLine />{/if}
              </Button>
            </div>
            <!-- How far up the ladder the set is: its damage as a share of the best one's. -->
            <div class="h-px" aria-hidden="true">
              <div class="h-full bg-primary/30" style:width="{share * 100}%"></div>
            </div>
            {#if open}
              <div class="border-t border-border p-3">
                <div class="mb-2 flex flex-wrap items-center justify-between gap-2">
                  <p class="text-xs text-muted-foreground tabular-nums">
                    {t('fitting.stats.cpu')}
                    {toResource(outcome.cpu)}
                    · {t('fitting.stats.powergrid')}
                    {toResource(outcome.powergrid)}
                    · {t('fitting.stats.calibration')}
                    {toResource(outcome.calibration)}
                  </p>
                  <div class="flex flex-wrap gap-2">
                    {#if !on}
                      <Button size="sm" disabled={searching} onclick={() => onuse(outcome.fit)}>
                        {t('fitting.results.use')}
                      </Button>
                    {/if}
                    <Button
                      variant="outline"
                      size="sm"
                      onclick={() => copyWithToasts(outcome.eft, t('fitting.paste.fit'))}
                    >
                      {t('fitting.paste.copy')}
                    </Button>
                  </div>
                </div>
                <ul class="grid grid-cols-[repeat(auto-fill,minmax(17rem,1fr))] gap-2">
                  {#each picks as { pick, count } (`${pick.type.id}-${pick.module_id}`)}
                    <li class="flex min-w-0 flex-col">
                      {#if pick.module_id !== null}
                        {@const module = { id: pick.module_id, name: pick.type.name }}
                        <div class="mb-1 flex h-5 items-center justify-between gap-2 text-xs">
                          <span class="text-muted-foreground tabular-nums">
                            {#if pick.owned}
                              {t('fitting.results.owned')}{pick.price ? ' · ' : ''}
                            {/if}
                            {pick.price ? toIskCompact(pick.price) : ''}
                          </span>
                          <Button
                            variant="ghost"
                            size="xs"
                            title={t('fitting.ignore.add', { name: pick.type.name })}
                            disabled={searching}
                            onclick={() => onignore(module)}
                          >
                            <EyeOff />
                            {t('fitting.ignore.short')}
                          </Button>
                        </div>
                        <FittingModulePeek moduleId={pick.module_id} />
                      {:else}
                        <div class="mb-1 h-5"></div>
                        <div class="flex-1">
                          <FittingTypeCard {pick} {count} />
                        </div>
                      {/if}
                    </li>
                  {/each}
                </ul>
              </div>
            {/if}
          </li>
        {/each}
      </ol>
      <p class="px-3 pt-1 text-xs text-muted-foreground">
        {t('fitting.results.proven')}
        <span class="hidden md:inline">{t('fitting.results.stepHint')}</span>
      </p>
    </div>
  {/if}
</div>
