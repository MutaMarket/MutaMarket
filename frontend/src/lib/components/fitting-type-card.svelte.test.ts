import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';

import FittingTypeCard from './fitting-type-card.svelte';
import type { Pick } from '#lib/fitting.ts';

function pick(overrides: Partial<Pick> = {}): Pick {
  return {
    type: { id: 15806, name: 'Republic Fleet Gyrostabilizer' },
    price: 84_000_000,
    module_id: null,
    contract_id: null,
    owned: false,
    meta_group_id: 4,
    ...overrides,
  };
}

describe('fitting-type-card.svelte', () => {
  it('shows the tier, the count and what the stack costs', async () => {
    const screen = await render(FittingTypeCard, { props: { pick: pick(), count: 3 } });
    await expect.element(screen.getByText('Republic Fleet Gyrostabilizer')).toBeVisible();
    await expect.element(screen.getByText('Faction', { exact: true })).toBeVisible();
    await expect.element(screen.getByText('x3')).toBeVisible();
    await expect.element(screen.getByText('252 million ISK')).toBeVisible();
    await expect.element(screen.getByText('84 million ISK each')).toBeVisible();
    // The faction accent of the market's cards.
    expect(screen.container.querySelector('.border-b-green-500')).not.toBeNull();
  });

  it('says so when there is no price, and names a plain item Tech I', async () => {
    const screen = await render(FittingTypeCard, {
      props: {
        pick: pick({
          type: { id: 26046, name: 'Large Projectile Burst Aerator I' },
          price: null,
          meta_group_id: 1,
        }),
        count: 1,
      },
    });
    await expect.element(screen.getByText('no price')).toBeVisible();
    await expect.element(screen.getByText('Tech I', { exact: true })).toBeVisible();
    expect(screen.container.querySelector('.border-b-gray-500')).not.toBeNull();
  });
});
