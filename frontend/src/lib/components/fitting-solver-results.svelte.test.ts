import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import FittingSolverResults from './fitting-solver-results.svelte';
import type { Outcome, Solution } from '#lib/fitting.ts';

function set(dps: number, price: number): Outcome {
  const resource = { used: 300, output: 750 };
  return {
    dps,
    price,
    priced: true,
    cpu: resource,
    powergrid: resource,
    calibration: resource,
    modules: [],
    rigs: [
      {
        type: { id: 26046, name: 'Large Projectile Burst Aerator I' },
        price,
        module_id: null,
        contract_id: null,
        owned: false,
        meta_group_id: 1,
      },
    ],
    fit: { name: `fit ${dps}` } as Outcome['fit'],
    eft: `eft ${dps}`,
  };
}

const solution: Solution = {
  before: { dps: 2000 },
  outcomes: [set(2500, 900_000_000), set(1900, 300_000_000)],
  candidates: 25,
  abyssals_seen: 524,
};

function props(overrides = {}) {
  return {
    solution: solution as Solution | null,
    searching: false,
    failure: '',
    owesBudget: false,
    fitted: '',
    onuse: vi.fn(),
    onignore: vi.fn(),
    onretry: vi.fn(),
    ...overrides,
  };
}

describe('fitting-solver-results.svelte', () => {
  it('lists the sets with their gain and what the step up costs', async () => {
    const given = props();
    const screen = await render(FittingSolverResults, { props: given });
    const rows = screen.container.querySelectorAll('ol > li');
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain('2,500');
    expect(rows[0].textContent).toContain('+25.0%');
    // 600 million for 600 DPS more.
    expect(rows[0].textContent).toContain('1.00');
    // Less than the fit has now, so its price buys nothing.
    expect(rows[1].textContent).toContain('-5.0%');
    expect(rows[1].querySelector('.text-negative')).not.toBeNull();
    await expect
      .element(screen.getByText('25 modules and 524 abyssal modules tried.'))
      .toBeVisible();

    await screen.getByRole('button', { name: 'Use this fit' }).nth(1).click();
    expect(given.onuse).toHaveBeenCalledExactlyOnceWith(solution.outcomes[1].fit);
  });

  it('marks the set that is on the fit', async () => {
    const screen = await render(FittingSolverResults, { props: props({ fitted: 'eft 1900' }) });
    await expect.element(screen.getByRole('button', { name: 'On your fit' })).toBeDisabled();
    await expect.element(screen.getByRole('button', { name: 'Use this fit' })).toBeEnabled();
  });

  it('keeps the last sets while it searches, but they cannot be used', async () => {
    const screen = await render(FittingSolverResults, { props: props({ searching: true }) });
    await expect.element(screen.getByText('Searching...')).toBeVisible();
    for (const button of screen.getByRole('button', { name: 'Use this fit' }).all()) {
      await expect.element(button).toBeDisabled();
    }
  });

  it('says why there are no sets', async () => {
    const owing = await render(FittingSolverResults, {
      props: props({ solution: null, owesBudget: true }),
    });
    await expect.element(owing.getByText('Set a budget', { exact: false })).toBeVisible();
    await owing.unmount();

    const given = props({ solution: null, failure: 'There are too many combinations to try.' });
    const failed = await render(FittingSolverResults, { props: given });
    await expect
      .element(failed.getByRole('alert'))
      .toHaveTextContent('There are too many combinations to try.');
    await failed.getByRole('button', { name: 'Try again' }).click();
    expect(given.onretry).toHaveBeenCalledOnce();
    await failed.unmount();

    const none = await render(FittingSolverResults, {
      props: props({ solution: { ...solution, outcomes: [] } }),
    });
    await expect.element(none.getByText('Nothing to fit', { exact: false })).toBeVisible();
  });
});
