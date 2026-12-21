<script lang="ts">
  // The damage solver (no legacy counterpart): paste a fit in EFT
  // text, put modules on and take them off, read
  // the fit's numbers, and let the solver find the damage modules that
  // give the most, from the market, from abyssal modules on contracts
  // and from the pilot's own. The fit lives in this page; every edit
  // goes through /api/fitting/fit, which answers with the fit and its
  // numbers. The text sits on the left and the fit on the right, as
  // tall as each other; below them the solver's options in a band, then
  // its sets in rows, each with its modules side by side and the abyssal
  // ones as the market's own cards.
  import { untrack } from 'svelte';
  import { page } from '$app/state';
  import Check from '@lucide/svelte/icons/check';
  import ChevronRight from '@lucide/svelte/icons/chevron-right';
  import Crown from '@lucide/svelte/icons/crown';
  import Crosshair from '@lucide/svelte/icons/crosshair';
  import EyeOff from '@lucide/svelte/icons/eye-off';
  import Plus from '@lucide/svelte/icons/plus';
  import X from '@lucide/svelte/icons/x';
  import CurrencyInput from '#lib/components/currency-input.svelte';
  import FittingModulePeek from '#lib/components/fitting-module-peek.svelte';
  import FittingTypeCard from '#lib/components/fitting-type-card.svelte';
  import FittingTypeSearch from '#lib/components/fitting-type-search.svelte';
  import GameImage from '#lib/components/game-image.svelte';
  import PageHeader from '#lib/components/page-header.svelte';
  import PageMeta from '#lib/components/page-meta.svelte';
  import { Button } from '#lib/components/ui/button/index.ts';
  import { Checkbox } from '#lib/components/ui/checkbox/index.ts';
  import { Label } from '#lib/components/ui/label/index.ts';
  import { copyWithToasts } from '#lib/export.ts';
  import {
    IGNORED_STORAGE_KEY,
    RACKS,
    RACK_SEARCH_KIND,
    SEARCH_TIERS,
    defaultSolveOptions,
    gain,
    needsBudget,
    showPicks,
    isOver,
    pricePerPoint,
    readIgnored,
    simulateEft,
    simulateFit,
    solve,
    toGain,
    toMillionsOfIsk,
    toResource,
    toStat,
    withDrones,
    withIgnored,
    withSlot,
    withoutDrones,
    withoutExtra,
    withoutIgnored,
    type Answer,
    type Fit,
    type Ignored,
    type Outcome,
    type Rack,
    type SearchTier,
    type Simulation,
    type Solution,
    type TypeRef,
  } from '#lib/fitting.ts';
  import { toIskCompact } from '#lib/format-number.ts';
  import { t } from '#lib/i18n.svelte.ts';
  import { notifyError } from '#lib/toast.ts';

  /** How long the page waits after a setting last changed before it
   * searches again, in ms: long enough to finish typing a budget. */
  const RESOLVE_DELAY = 600;

  /** The steps of the how-it-works list shown before a fit is pasted,
   * fitting.howto.step{n}Title/Body. */
  const HOWTO_STEPS = [1, 2, 3, 4];

  /** How many drones a picked type comes as: a full flight. */
  const DRONE_FLIGHT = 5;

  const signedIn = $derived(Boolean(page.data.nav?.user));
  // The solver is a premium feature; admins pass, like on the API.
  const premium = $derived(
    Boolean(page.data.nav?.user?.has_premium || page.data.nav?.user?.is_admin),
  );

  let text = $state('');
  let simulation = $state<Simulation | null>(null);
  let busy = $state(false);
  let failure = $state('');
  /** The empty slot a module is being picked for. */
  let picking = $state<{ rack: Rack; index: number } | null>(null);

  let options = $state(defaultSolveOptions());
  let solving = $state(false);
  let solution = $state<Solution | null>(null);
  /** The abyssal module whose card is open, by where it is listed. */
  let peeked = $state<string | null>(null);
  /** The set whose modules are shown, by its place in the list. */
  let expanded = $state<number | null>(null);
  const togglePeek = (key: string) => (peeked = peeked === key ? null : key);

  // The modules the solver leaves out, kept between visits.
  let ignored = $state<Ignored[]>([]);
  $effect(() => {
    ignored = readIgnored(localStorage.getItem(IGNORED_STORAGE_KEY));
  });
  /** Changes the list, and searches again when sets are on screen:
   * they were found with the list as it was. */
  function setIgnored(list: Ignored[]) {
    ignored = list;
    localStorage.setItem(IGNORED_STORAGE_KEY, JSON.stringify(list));
    if (solution) {
      void runSolver();
    }
  }
  /** Leaves a module out and searches again without it. */
  function ignore(module: Ignored) {
    setIgnored(withIgnored(ignored, module));
  }

  async function show(call: Promise<Answer<Simulation>>) {
    busy = true;
    const result = await call;
    busy = false;
    picking = null;
    if (result.ok) {
      simulation = result.data;
      text = result.data.eft;
      failure = '';
      // The sets found belong to the fit as it was.
      solution = null;
      peeked = null;
    } else {
      failure = result.message || t('fitting.errors.failed');
    }
  }

  function edit(fit: Fit) {
    return show(simulateFit(fit));
  }

  /** The options the sets on screen were found with, and which search
   * is the latest: answers can come back out of order. */
  let solvedWith = '';
  let latestSolve = 0;

  async function runSolver() {
    if (!simulation || owesBudget || !premium) {
      return;
    }
    const request = ++latestSolve;
    solvedWith = JSON.stringify(options);
    solving = true;
    const result = await solve(
      simulation.fit,
      { ...options, owned: options.owned && signedIn },
      ignored,
    );
    if (request !== latestSolve) {
      return;
    }
    solving = false;
    peeked = null;
    if (result.ok) {
      solution = result.data;
      expanded = null;
    } else {
      notifyError(t('fitting.errors.solveTitle'), result.message || t('fitting.errors.failed'));
    }
  }

  // With sets on screen, a changed setting searches again by itself,
  // once the pilot has stopped changing things: the sets shown would
  // otherwise answer a question that is no longer asked.
  $effect(() => {
    const asked = JSON.stringify(options);
    if (asked === solvedWith || !untrack(() => solution)) {
      return;
    }
    const timer = setTimeout(() => void runSolver(), RESOLVE_DELAY);
    return () => clearTimeout(timer);
  });

  function toggleTier(tier: SearchTier, on: boolean) {
    options.tiers = on ? [...options.tiers, tier] : options.tiers.filter((other) => other !== tier);
  }

  const owesBudget = $derived(needsBudget(options));

  const before = $derived(
    solution ? (options.goal === 'volley' ? solution.before.volley : solution.before.dps) : 0,
  );
  const score = (outcome: Outcome) => (options.goal === 'volley' ? outcome.volley : outcome.dps);
  const typeIcon = (id: number) => `https://images.evetech.net/types/${id}/icon?size=64`;
</script>

<PageMeta title={t('meta.damageSolver.title')} description={t('meta.damageSolver.description')} />

<!-- The premium pitch: shown before a fit is pasted, and where the
  search button would be once one is. -->
{#snippet pitch()}
  <div
    class="flex flex-wrap items-center justify-between gap-4 rounded-lg border border-primary/30 bg-primary/5 p-4"
  >
    <div class="max-w-2xl">
      <h3 class="flex items-center gap-2 text-sm font-medium">
        <Crown class="size-4 text-primary" stroke-width={1.5} />
        {t('fitting.premium.title')}
      </h3>
      <p class="mt-1 text-xs text-muted-foreground">{t('fitting.premium.body')}</p>
      <ul class="mt-2 flex flex-wrap gap-x-6 gap-y-1 text-xs">
        {#each ['one', 'two', 'three'] as const as point (point)}
          <li class="flex items-center gap-1.5">
            <Check class="size-3 text-primary" />
            {t(`fitting.premium.points.${point}`)}
          </li>
        {/each}
      </ul>
    </div>
    <Button size="lg" href="/premium">
      {signedIn ? t('fitting.premium.cta') : t('fitting.premium.signIn')}
    </Button>
  </div>
{/snippet}

{#snippet check(
  id: string,
  label: string,
  checked: boolean,
  onchange: (on: boolean) => void,
  disabled = false,
)}
  <div class="flex items-center gap-2">
    <Checkbox {id} {checked} {disabled} onCheckedChange={(on) => onchange(on === true)} />
    <Label class="cursor-pointer text-xs" for={id}>{label}</Label>
  </div>
{/snippet}

<div>
  <PageHeader title={t('fitting.page.title')} subtitle={t('fitting.page.subtitle')}>
    {#snippet icon()}
      <div class="grid size-10 place-items-center rounded-lg border border-border bg-card-1">
        <Crosshair class="size-5 text-primary" stroke-width={1.5} />
      </div>
    {/snippet}
  </PageHeader>

  <div class="grid gap-4 lg:grid-cols-2">
    <!-- Paste or start -->
    <section class="hud-frame flex flex-col gap-2 p-3">
      <Label class="hud-label" for="fitting-eft">{t('fitting.paste.label')}</Label>
      <textarea
        id="fitting-eft"
        class="min-h-36 w-full flex-1 resize-none rounded-lg border border-border bg-input/30 p-2 font-mono text-xs focus-visible:ring-1 focus-visible:ring-ring focus-visible:outline-none"
        placeholder={t('fitting.paste.placeholder')}
        spellcheck="false"
        bind:value={text}></textarea>
      {#if failure}
        <p class="text-xs text-destructive" role="alert">{failure}</p>
      {/if}
      <div class="flex flex-wrap items-center gap-2">
        <Button disabled={busy || text.trim() === ''} onclick={() => show(simulateEft(text))}>
          {t('fitting.paste.simulate')}
        </Button>
        {#if simulation}
          <Button
            variant="outline"
            onclick={() => copyWithToasts(simulation?.eft ?? '', t('fitting.paste.fit'))}
          >
            {t('fitting.paste.copy')}
          </Button>
        {/if}
      </div>
      {#if simulation && simulation.unknown.length > 0}
        <div class="text-xs text-muted-foreground">
          <p class="text-amber-500">{t('fitting.paste.unknown')}</p>
          <ul class="list-inside list-disc">
            {#each simulation.unknown as line, index (index)}
              <li class="truncate">{line}</li>
            {/each}
          </ul>
        </div>
      {/if}
    </section>

    <!-- The fit -->
    <section class="hud-frame flex flex-col gap-3 p-3" aria-busy={busy}>
      {#if simulation}
        {@const fit = simulation.fit}
        {@const stats = simulation.stats}
        <div class="flex items-center gap-3">
          <GameImage src={typeIcon(fit.ship.id)} alt="" class="size-10 rounded-lg" />
          <div class="min-w-0 flex-1">
            <h2 class="truncate text-sm font-medium">{fit.ship.name}</h2>
            <p class="truncate text-xs text-muted-foreground">{fit.name}</p>
          </div>
          <dl class="flex gap-4 text-right">
            {#each [{ label: t('fitting.stats.dps'), value: stats.damage.dps }, { label: t('fitting.stats.volley'), value: stats.damage.volley }, { label: t('fitting.stats.ehp'), value: stats.ehp }] as stat (stat.label)}
              <div>
                <dt class="hud-label">{stat.label}</dt>
                <dd class="text-lg leading-tight font-semibold tabular-nums">
                  {toStat(stat.value)}
                </dd>
              </div>
            {/each}
          </dl>
        </div>
        <dl class="grid grid-cols-2 gap-x-6 gap-y-0.5 text-xs">
          {#each [{ label: t('fitting.stats.cpu'), resource: stats.resources.cpu }, { label: t('fitting.stats.powergrid'), resource: stats.resources.powergrid }, { label: t('fitting.stats.calibration'), resource: stats.resources.calibration }, { label: t('fitting.stats.droneBandwidth'), resource: stats.resources.drone_bandwidth }] as row (row.label)}
            <div class="flex justify-between gap-2">
              <dt class="text-muted-foreground">{row.label}</dt>
              <dd class="tabular-nums {isOver(row.resource) ? 'text-destructive' : ''}">
                {toResource(row.resource)}
              </dd>
            </div>
          {/each}
        </dl>

        {#each RACKS as rack (rack)}
          {#if fit[rack].length > 0}
            <div>
              <h3 class="hud-label mb-0.5">{t(`fitting.racks.${rack}`)}</h3>
              <ul class="flex flex-col gap-0.5">
                {#each fit[rack] as fitted, index (index)}
                  {@const type = fitted === null ? null : 'type' in fitted ? fitted.type : fitted}
                  {@const moduleId = fitted && 'module_id' in fitted ? fitted.module_id : null}
                  {@const key = `fit-${rack}-${index}`}
                  <li class="rounded bg-card-2 px-2 text-xs">
                    <div class="flex min-h-7 items-center gap-2">
                      {#if type}
                        <GameImage src={typeIcon(type.id)} alt="" class="size-5 shrink-0" />
                        <span class="min-w-0 flex-1 truncate">
                          {#if moduleId !== null}
                            <button
                              type="button"
                              class="cursor-pointer text-primary hover:underline"
                              aria-expanded={peeked === key}
                              onclick={() => togglePeek(key)}
                            >
                              {type.name}
                            </button>
                          {:else}
                            {type.name}
                          {/if}{#if fitted && 'charge' in fitted && fitted.charge}<span
                              class="text-muted-foreground">, {fitted.charge.name}</span
                            >{/if}
                          {#if fitted && 'state' in fitted && fitted.state === 'offline'}
                            <span class="text-muted-foreground">({t('fitting.racks.offline')})</span
                            >
                          {/if}
                        </span>
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          aria-label={t('fitting.racks.remove', { name: type.name })}
                          disabled={busy}
                          onclick={() => edit(withSlot(fit, rack, index, null))}
                        >
                          <X />
                        </Button>
                      {:else if picking?.rack === rack && picking.index === index}
                        <div class="flex-1 py-0.5">
                          <FittingTypeSearch
                            kind={RACK_SEARCH_KIND[rack]}
                            label={t('fitting.search.module')}
                            autofocus
                            oncancel={() => (picking = null)}
                            onpick={(picked) => edit(withSlot(fit, rack, index, picked))}
                          />
                        </div>
                      {:else}
                        <button
                          type="button"
                          class="flex flex-1 cursor-pointer items-center gap-2 text-left text-muted-foreground hover:text-foreground"
                          onclick={() => (picking = { rack, index })}
                        >
                          <Plus class="size-4" stroke-width={1.5} />
                          {t('fitting.racks.empty')}
                        </button>
                      {/if}
                    </div>
                    {#if moduleId !== null && peeked === key}
                      <FittingModulePeek {moduleId} />
                    {/if}
                  </li>
                {/each}
              </ul>
            </div>
          {/if}
        {/each}

        <div>
          <h3 class="hud-label mb-0.5">{t('fitting.racks.drones')}</h3>
          <ul class="mb-1 flex flex-col gap-0.5">
            {#each fit.drones as stack, index (stack.type.id)}
              <li class="flex min-h-7 items-center gap-2 rounded bg-card-2 px-2 text-xs">
                <GameImage src={typeIcon(stack.type.id)} alt="" class="size-5 shrink-0" />
                <span class="min-w-0 flex-1 truncate">{stack.type.name} x{stack.count}</span>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label={t('fitting.racks.remove', { name: stack.type.name })}
                  disabled={busy}
                  onclick={() => edit(withoutDrones(fit, index))}
                >
                  <X />
                </Button>
              </li>
            {/each}
          </ul>
          <FittingTypeSearch
            kind="drone"
            label={t('fitting.search.drone')}
            onpick={(picked) => edit(withDrones(fit, picked, DRONE_FLIGHT))}
          />
        </div>

        {#if fit.extra.length > 0}
          <details class="group">
            <summary class="hud-label cursor-pointer select-none hover:text-foreground">
              {t('fitting.racks.extra')} ({fit.extra.length})
            </summary>
            <ul class="mt-0.5 flex flex-col gap-0.5">
              {#each fit.extra as line, index (index)}
                <li
                  class="flex min-h-7 items-center gap-2 rounded bg-card-2 px-2 text-xs text-muted-foreground"
                >
                  <span class="min-w-0 flex-1 truncate">{line}</span>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label={t('fitting.racks.remove', { name: line })}
                    disabled={busy}
                    onclick={() => edit(withoutExtra(fit, index))}
                  >
                    <X />
                  </Button>
                </li>
              {/each}
            </ul>
          </details>
        {/if}

        {#if stats.problems.length > 0}
          <ul class="text-xs text-destructive">
            {#each stats.problems as problem, index (index)}
              <li>{problem}</li>
            {/each}
          </ul>
        {/if}
      {:else}
        <!-- Nothing pasted yet: how the page works -->
        <div class="m-auto flex max-w-lg flex-col gap-4 py-6">
          <h2 class="text-sm font-medium">{t('fitting.howto.title')}</h2>
          <ol class="flex flex-col gap-3">
            {#each HOWTO_STEPS as step (step)}
              <li class="grid grid-cols-[2rem_1fr] gap-x-3">
                <span
                  class="row-span-2 grid size-8 place-items-center rounded-lg border border-border bg-card-1 text-sm font-semibold text-primary"
                >
                  {step}
                </span>
                <h3 class="text-sm">{t(`fitting.howto.step${step}Title`)}</h3>
                <p class="text-xs text-muted-foreground">{t(`fitting.howto.step${step}Body`)}</p>
              </li>
            {/each}
          </ol>
          <p class="text-xs text-muted-foreground">{t('fitting.howto.note')}</p>
        </div>
      {/if}
    </section>

    {#if !simulation && !premium}
      <div class="lg:col-span-2">{@render pitch()}</div>
    {/if}

    {#if simulation}
      <!-- The solver's options: what it may spend, what it may try,
           and what it may do to the fit -->
      <section class="hud-frame flex flex-col gap-3 p-3 lg:col-span-2">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 class="text-sm font-medium">{t('fitting.solver.title')}</h2>
            <p class="text-xs text-muted-foreground">{t('fitting.solver.subtitle')}</p>
          </div>
          <div class="flex items-center gap-2">
            <span class="hud-label" id="fitting-goal">{t('fitting.solver.goal')}</span>
            <div
              class="flex rounded-lg border border-border p-0.5"
              role="radiogroup"
              aria-labelledby="fitting-goal"
            >
              {#each ['dps', 'volley'] as const as goal (goal)}
                <Button
                  role="radio"
                  aria-checked={options.goal === goal}
                  variant={options.goal === goal ? 'default' : 'ghost'}
                  size="sm"
                  class="min-w-16"
                  onclick={() => (options.goal = goal)}
                >
                  {t(`fitting.solver.goals.${goal}`)}
                </Button>
              {/each}
            </div>
          </div>
        </div>

        <div class="grid items-stretch gap-3 md:grid-cols-3">
          <div class="flex flex-col gap-2 rounded-lg bg-card-2 p-3">
            <h3 class="text-xs font-medium">{t('fitting.solver.groups.budget')}</h3>
            <CurrencyInput
              label={t('fitting.solver.budgetEach')}
              value={options.budgetEach}
              empty={t('fitting.solver.budgetEach')}
              onchange={(value) => (options.budgetEach = value)}
            />
            <CurrencyInput
              label={t('fitting.solver.budgetTotal')}
              value={options.budgetTotal}
              empty={t('fitting.solver.budgetTotal')}
              onchange={(value) => (options.budgetTotal = value)}
            />
            <p class="text-xs {owesBudget ? 'text-amber-500' : 'text-muted-foreground'}">
              {owesBudget ? t('fitting.solver.budgetRequired') : t('fitting.solver.budgetHint')}
            </p>
          </div>

          <div class="flex flex-col gap-3 rounded-lg bg-card-2 p-3">
            <h3 class="text-xs font-medium">{t('fitting.solver.groups.candidates')}</h3>
            <fieldset>
              <legend class="hud-label mb-1.5">{t('fitting.solver.tiers')}</legend>
              <div class="grid grid-cols-2 gap-1.5">
                {#each SEARCH_TIERS as tier (tier)}
                  {@render check(
                    `fitting-tier-${tier}`,
                    t(`fitting.solver.tierNames.${tier}`),
                    options.tiers.includes(tier),
                    (on) => toggleTier(tier, on),
                  )}
                {/each}
              </div>
            </fieldset>
            <fieldset class="flex flex-col gap-1.5">
              <legend class="hud-label mb-1.5">{t('fitting.solver.abyssals')}</legend>
              {@render check(
                'fitting-contracts',
                t('fitting.solver.contracts'),
                options.contracts,
                (on) => (options.contracts = on),
              )}
              {@render check(
                'fitting-owned',
                t('fitting.solver.owned'),
                options.owned && signedIn,
                (on) => (options.owned = on),
                !signedIn,
              )}
              {#if !signedIn}
                <p class="text-xs text-muted-foreground">{t('fitting.solver.ownedSignIn')}</p>
              {:else if options.owned}
                <div class="ml-6 flex flex-col gap-1.5 border-l border-border pl-3">
                  {@render check(
                    'fitting-owned-fitted',
                    t('fitting.solver.ownedFitted'),
                    options.ownedFitted,
                    (on) => (options.ownedFitted = on),
                  )}
                  {@render check(
                    'fitting-owned-safety',
                    t('fitting.solver.ownedAssetSafety'),
                    options.ownedAssetSafety,
                    (on) => (options.ownedAssetSafety = on),
                  )}
                  {@render check(
                    'fitting-owned-estimate',
                    t('fitting.solver.ownedAtEstimate'),
                    options.ownedAtEstimate,
                    (on) => (options.ownedAtEstimate = on),
                  )}
                </div>
              {/if}
            </fieldset>
          </div>

          <div class="flex flex-col gap-1.5 rounded-lg bg-card-2 p-3">
            <h3 class="mb-0.5 text-xs font-medium">{t('fitting.solver.groups.fit')}</h3>
            {@render check(
              'fitting-refit',
              t('fitting.solver.refit'),
              options.refit,
              (on) => (options.refit = on),
            )}
            {@render check(
              'fitting-cpu',
              t('fitting.solver.ignoreCpu'),
              options.cpu === 'ignored',
              (on) => (options.cpu = on ? 'ignored' : 'ship'),
            )}
            {@render check(
              'fitting-powergrid',
              t('fitting.solver.ignorePowergrid'),
              options.powergrid === 'ignored',
              (on) => (options.powergrid = on ? 'ignored' : 'ship'),
            )}
            {@render check(
              'fitting-drones',
              t('fitting.solver.ignoreDrones'),
              !options.drones,
              (on) => (options.drones = !on),
            )}
            {#if ignored.length > 0}
              <div class="mt-2 border-t border-border pt-2">
                <div class="mb-1 flex items-center justify-between">
                  <h3 class="hud-label">{t('fitting.ignore.title', { count: ignored.length })}</h3>
                  <Button
                    variant="link"
                    size="xs"
                    disabled={solving}
                    onclick={() => setIgnored([])}
                  >
                    {t('fitting.ignore.clear')}
                  </Button>
                </div>
                <ul class="flex max-h-28 flex-col gap-1 overflow-y-auto text-xs">
                  {#each ignored as module (module.id)}
                    <li class="flex items-center gap-1 rounded bg-card-2 pl-2">
                      <a
                        class="min-w-0 flex-1 truncate hover:underline"
                        href="/modules/{module.id}"
                      >
                        {module.name}
                        <span class="text-muted-foreground">#{module.id}</span>
                      </a>
                      <Button
                        variant="ghost"
                        size="icon-sm"
                        aria-label={t('fitting.ignore.remove', { name: module.name })}
                        disabled={solving}
                        onclick={() => setIgnored(withoutIgnored(ignored, module.id))}
                      >
                        <X />
                      </Button>
                    </li>
                  {/each}
                </ul>
              </div>
            {/if}
          </div>
        </div>

        {#if premium}
          <Button
            class="self-start"
            size="lg"
            disabled={solving || busy || owesBudget}
            onclick={runSolver}
          >
            {solving ? t('fitting.solver.solving') : t('fitting.solver.solve')}
          </Button>
        {:else}
          {@render pitch()}
        {/if}
      </section>
    {/if}

    <!-- The solver's sets: a row each, its modules side by side -->
    {#if solution}
      <section
        class="hud-frame flex flex-col gap-2 p-3 lg:col-span-2"
        aria-live="polite"
        aria-busy={solving}
      >
        <div class="flex flex-wrap items-baseline justify-between gap-2">
          <h2 class="hud-label">{t('fitting.results.title')}</h2>
          {#if solution.outcomes.length > 0}
            <p class="text-xs text-muted-foreground">
              {t('fitting.results.summary', {
                candidates: solution.candidates,
                abyssals: solution.abyssals_seen,
              })}
              {solution.proven ? t('fitting.results.proven') : t('fitting.results.unproven')}
            </p>
          {/if}
        </div>
        {#if solution.outcomes.length === 0}
          <p class="text-sm text-muted-foreground">{t('fitting.results.none')}</p>
        {:else}
          <!-- Collapsed, the sets read as a table to compare them by;
               one at a time opens to its modules' cards. -->
          <div
            class="hud-label hidden grid-cols-[1.5rem_5.5rem_4.5rem_8rem_8rem_minmax(0,1fr)_11rem] items-center gap-3 px-3 lg:grid"
            aria-hidden="true"
          >
            <span>#</span>
            <span>{t(`fitting.solver.goals.${options.goal}`)}</span>
            <span>{t('fitting.results.columns.gain')}</span>
            <span>{t('fitting.results.columns.price')}</span>
            <span class="text-right lg:pr-6"
              >{t(`fitting.results.columns.per.${options.goal}`)}</span
            >
            <span>{t('fitting.results.columns.modules')}</span>
            <span></span>
          </div>
          <ol class="flex flex-col gap-1">
            {#each solution.outcomes as outcome, index (index)}
              {@const picks = showPicks([...outcome.modules, ...outcome.rigs])}
              {@const perPoint = pricePerPoint(outcome.price, before, score(outcome))}
              {@const open = expanded === index}
              <li class="rounded-lg bg-card-2 {open ? 'ring-1 ring-primary/40' : ''}">
                <div class="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-1.5">
                  <button
                    type="button"
                    class="grid min-w-0 flex-1 cursor-pointer grid-cols-[1.5rem_5.5rem_4.5rem_minmax(0,1fr)] items-center gap-3 text-left lg:grid-cols-[1.5rem_5.5rem_4.5rem_8rem_8rem_minmax(0,1fr)]"
                    aria-expanded={open}
                    aria-label={t('fitting.results.expand', { number: index + 1 })}
                    onclick={() => (expanded = open ? null : index)}
                  >
                    <span class="flex items-center text-xs text-muted-foreground tabular-nums">
                      <ChevronRight class="size-3 transition-transform {open ? 'rotate-90' : ''}" />
                      {index + 1}
                    </span>
                    <span class="text-base leading-tight font-semibold tabular-nums">
                      {toStat(score(outcome))}
                    </span>
                    <span class="text-xs text-positive tabular-nums">
                      {toGain(gain(before, score(outcome)))}
                    </span>
                    <span class="hidden text-sm tabular-nums lg:block">
                      {outcome.priced || outcome.price > 0
                        ? toIskCompact(outcome.price)
                        : t('fitting.results.noPrice')}{outcome.priced || outcome.price === 0
                        ? ''
                        : ' +'}
                    </span>
                    <span
                      class="hidden text-right text-xs text-muted-foreground tabular-nums lg:block lg:pr-6"
                    >
                      {perPoint === null ? '' : toMillionsOfIsk(perPoint)}
                    </span>
                    <span class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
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
                  <div class="flex items-center justify-end gap-2 lg:w-[11rem]">
                    <Button
                      variant="outline"
                      size="sm"
                      onclick={() => copyWithToasts(outcome.eft, t('fitting.paste.fit'))}
                    >
                      {t('fitting.paste.copy')}
                    </Button>
                    <Button size="sm" disabled={busy} onclick={() => edit(outcome.fit)}>
                      {t('fitting.results.use')}
                    </Button>
                  </div>
                </div>
                {#if open}
                  <div class="border-t border-border p-3">
                    <p class="mb-2 text-xs text-muted-foreground tabular-nums">
                      <span class="lg:hidden">
                        {outcome.priced || outcome.price > 0 ? toIskCompact(outcome.price) : ''}
                        ·
                      </span>
                      {t('fitting.stats.cpu')}
                      <span class={isOver(outcome.cpu) ? 'text-destructive' : ''}>
                        {toResource(outcome.cpu)}
                      </span>
                      · {t('fitting.stats.powergrid')}
                      <span class={isOver(outcome.powergrid) ? 'text-destructive' : ''}>
                        {toResource(outcome.powergrid)}
                      </span>
                      · {t('fitting.stats.calibration')}
                      {toResource(outcome.calibration)}
                    </p>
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
                                disabled={solving}
                                onclick={() => ignore(module)}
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
        {/if}
      </section>
    {/if}
  </div>
</div>
