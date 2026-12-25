<script lang="ts">
  // What the damage solver may spend, what it may try and what it may do
  // to the fit (no legacy counterpart). There is nothing to press: the
  // page searches again when an option changes.
  import X from '@lucide/svelte/icons/x';
  import CurrencyInput from '#lib/components/currency-input.svelte';
  import { Button } from '#lib/components/ui/button/index.ts';
  import { Checkbox } from '#lib/components/ui/checkbox/index.ts';
  import { Label } from '#lib/components/ui/label/index.ts';
  import {
    SEARCH_TIERS,
    withoutIgnored,
    type Ignored,
    type SearchTier,
    type SolveOptions,
  } from '#lib/fitting.ts';
  import { t } from '#lib/i18n.svelte.ts';

  let {
    options = $bindable(),
    ignored,
    signedIn,
    onignored,
  }: {
    options: SolveOptions;
    /** The abyssal modules left out. */
    ignored: Ignored[];
    /** Only a signed-in pilot has modules of their own to try. */
    signedIn: boolean;
    onignored: (list: Ignored[]) => void;
  } = $props();

  function toggleTier(tier: SearchTier, on: boolean) {
    options.tiers = on ? [...options.tiers, tier] : options.tiers.filter((other) => other !== tier);
  }
</script>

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

<div class="grid content-start gap-x-6 gap-y-4 sm:grid-cols-2 xl:grid-cols-1">
  <fieldset class="flex flex-col gap-2">
    <legend class="hud-label mb-1.5">{t('fitting.solver.groups.budget')}</legend>
    <CurrencyInput
      label={t('fitting.solver.budgetTotal')}
      value={options.budgetTotal}
      empty={t('fitting.solver.budgetTotal')}
      onchange={(value) => (options.budgetTotal = value)}
    />
    <CurrencyInput
      label={t('fitting.solver.budgetEach')}
      value={options.budgetEach}
      empty={t('fitting.solver.budgetEach')}
      onchange={(value) => (options.budgetEach = value)}
    />
    <p class="text-xs text-muted-foreground">{t('fitting.solver.budgetHint')}</p>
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
    <legend class="hud-label mb-1.5">{t('fitting.solver.groups.fit')}</legend>
    {@render check(
      'fitting-refit',
      t('fitting.solver.refit'),
      options.refit,
      (on) => (options.refit = on),
    )}
    {@render check(
      'fitting-drones',
      t('fitting.solver.ignoreDrones'),
      !options.drones,
      (on) => (options.drones = !on),
    )}
  </fieldset>

  {#if ignored.length > 0}
    <div>
      <div class="mb-1 flex items-center justify-between">
        <h3 class="hud-label">{t('fitting.ignore.title', { count: ignored.length })}</h3>
        <Button variant="link" size="xs" onclick={() => onignored([])}>
          {t('fitting.ignore.clear')}
        </Button>
      </div>
      <ul class="flex max-h-28 flex-col gap-1 overflow-y-auto text-xs">
        {#each ignored as module (module.id)}
          <li class="flex items-center gap-1 rounded bg-card-2 pl-2">
            <a class="min-w-0 flex-1 truncate hover:underline" href="/modules/{module.id}">
              {module.name}
              <span class="text-muted-foreground">#{module.id}</span>
            </a>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={t('fitting.ignore.remove', { name: module.name })}
              onclick={() => onignored(withoutIgnored(ignored, module.id))}
            >
              <X />
            </Button>
          </li>
        {/each}
      </ul>
    </div>
  {/if}
</div>
