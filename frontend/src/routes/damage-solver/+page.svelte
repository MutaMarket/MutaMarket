<script lang="ts">
  // The damage solver (no legacy counterpart): paste a fit in EFT
  // text, put modules on and take them off, read
  // the fit's numbers, and let the solver find the damage modules that
  // give the most, from the market, from abyssal modules on contracts
  // and from the pilot's own. The fit lives in this page; every edit
  // goes through /api/fitting/fit, which answers with the fit and its
  // numbers. The text sits on the left and the fit on the right, as
  // tall as each other; below them the solver, its options beside the
  // sets they lead to. It searches by itself with every change.
  import { untrack } from 'svelte';
  import { page } from '$app/state';
  import Check from '@lucide/svelte/icons/check';
  import Crown from '@lucide/svelte/icons/crown';
  import Crosshair from '@lucide/svelte/icons/crosshair';
  import Plus from '@lucide/svelte/icons/plus';
  import X from '@lucide/svelte/icons/x';
  import FittingModulePeek from '#lib/components/fitting-module-peek.svelte';
  import FittingSolverOptions from '#lib/components/fitting-solver-options.svelte';
  import FittingSolverResults from '#lib/components/fitting-solver-results.svelte';
  import FittingTypeSearch from '#lib/components/fitting-type-search.svelte';
  import GameImage from '#lib/components/game-image.svelte';
  import PageHeader from '#lib/components/page-header.svelte';
  import PageMeta from '#lib/components/page-meta.svelte';
  import { Button } from '#lib/components/ui/button/index.ts';
  import { Label } from '#lib/components/ui/label/index.ts';
  import { copyWithToasts } from '#lib/export.ts';
  import {
    IGNORED_STORAGE_KEY,
    RACKS,
    RACK_SEARCH_KIND,
    defaultSolveOptions,
    needsBudget,
    isOver,
    readIgnored,
    simulateEft,
    simulateFit,
    solve,
    solveBody,
    toResource,
    toStat,
    withDrones,
    withIgnored,
    withSlot,
    withoutDrones,
    withoutExtra,
    type Answer,
    type Fit,
    type Ignored,
    type Rack,
    type Simulation,
    type Solution,
    type TypeRef,
  } from '#lib/fitting.ts';
  import { t } from '#lib/i18n.svelte.ts';

  /** How long the page waits after the last change before it asks the
   * solver, in ms: typing a budget is one question, not one per digit. */
  const SOLVE_DELAY = 300;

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
  let solution = $state<Solution | null>(null);
  /** Why the last search has no answer; empty when it has. */
  let unsolved = $state('');
  /** The abyssal module whose card is open, by where it is listed. */
  let peeked = $state<string | null>(null);
  const togglePeek = (key: string) => (peeked = peeked === key ? null : key);

  // The modules the solver leaves out, kept between visits.
  let ignored = $state<Ignored[]>([]);
  $effect(() => {
    ignored = readIgnored(localStorage.getItem(IGNORED_STORAGE_KEY));
  });
  function setIgnored(list: Ignored[]) {
    ignored = list;
    localStorage.setItem(IGNORED_STORAGE_KEY, JSON.stringify(list));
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
      peeked = null;
    } else {
      failure = result.message || t('fitting.errors.failed');
    }
  }

  function edit(fit: Fit) {
    return show(simulateFit(fit));
  }

  const owesBudget = $derived(needsBudget(options));

  /** What the solver is asked by now; null while there is nothing to ask. */
  const body = $derived(
    simulation && premium && !owesBudget
      ? solveBody(simulation.fit, { ...options, owned: options.owned && signedIn }, ignored)
      : null,
  );
  const question = $derived(body && JSON.stringify(body));
  /** The question the sets on screen answer. */
  let answered = $state<string | null>(null);
  const searching = $derived(question !== null && question !== answered);
  /** Which search is the latest: answers can come back out of order. */
  let latestSolve = 0;

  async function runSolver() {
    const asked = question;
    if (asked === null || body === null) {
      return;
    }
    const request = ++latestSolve;
    answered = null;
    const result = await solve(body);
    if (request !== latestSolve) {
      return;
    }
    answered = asked;
    peeked = null;
    solution = result.ok ? result.data : null;
    unsolved = result.ok ? '' : result.message || t('fitting.errors.failed');
  }

  // The solver answers in a fraction of a second, so there is no button:
  // it is asked whenever the fit, the options or the ignore list change.
  $effect(() => {
    if (question === null) {
      // An answer still on its way is to a question no longer asked.
      latestSolve += 1;
      answered = null;
      solution = null;
      unsolved = '';
      return;
    }
    if (question === untrack(() => answered)) {
      return;
    }
    const timer = setTimeout(() => void runSolver(), SOLVE_DELAY);
    return () => clearTimeout(timer);
  });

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
        bind:value={text}
      ></textarea>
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
            {#each
              [
                { label: t('fitting.stats.dps'), value: stats.damage.dps },
                { label: t('fitting.stats.volley'), value: stats.damage.volley },
                { label: t('fitting.stats.ehp'), value: stats.ehp },
              ] as stat (stat.label)
            }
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
          {#each
            [
              { label: t('fitting.stats.cpu'), resource: stats.resources.cpu },
              { label: t('fitting.stats.powergrid'), resource: stats.resources.powergrid },
              { label: t('fitting.stats.calibration'), resource: stats.resources.calibration },
              {
                label: t('fitting.stats.droneBandwidth'),
                resource: stats.resources.drone_bandwidth,
              },
            ] as row (row.label)
          }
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
                          {/if}{#if fitted && 'charge' in fitted && fitted.charge}
                            <span class="text-muted-foreground">, {fitted.charge.name}</span>
                          {/if}
                          {#if fitted && 'state' in fitted && fitted.state === 'offline'}
                            <span class="text-muted-foreground">
                              ({t('fitting.racks.offline')})
                            </span>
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
      <!-- The solver: its options beside the sets they lead to -->
      <section class="hud-frame flex flex-col gap-4 p-3 lg:col-span-2">
        <div>
          <h2 class="text-sm font-medium">{t('fitting.solver.title')}</h2>
          <p class="text-xs text-muted-foreground">{t('fitting.solver.subtitle')}</p>
        </div>
        {#if premium}
          <div class="grid gap-6 xl:grid-cols-[16rem_minmax(0,1fr)]">
            <FittingSolverOptions bind:options {ignored} {signedIn} onignored={setIgnored} />
            <FittingSolverResults
              {solution}
              {searching}
              {owesBudget}
              failure={unsolved}
              fitted={simulation.eft}
              onuse={edit}
              onignore={(module) => setIgnored(withIgnored(ignored, module))}
              onretry={() => void runSolver()}
            />
          </div>
        {:else}
          {@render pitch()}
        {/if}
      </section>
    {/if}
  </div>
</div>
