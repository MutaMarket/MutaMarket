import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

vi.mock('$app/state', () => ({
  page: {
    url: new URL('https://mutamarket.com/damage-solver'),
    data: { nav: { user: { has_premium: true } } },
  },
}));

const SolverPage = (await import('./+page.svelte')).default;

const resource = { used: 1, output: 10 };
const simulation = {
  fit: {
    name: 'Fixture',
    ship: { id: 28665, name: 'Vargur' },
    high: [],
    mid: [],
    low: [],
    rigs: [],
    subsystems: [],
    drones: [],
    implants: [],
    boosters: [],
    extra: [],
  },
  stats: {
    slots: {},
    resources: {
      cpu: resource,
      powergrid: resource,
      calibration: resource,
      drone_bandwidth: resource,
      drone_bay: resource,
    },
    damage: { dps: 2000, weapon_dps: 2000, drone_dps: 0, volley: 5000 },
    ehp: 1,
    problems: [],
  },
  eft: '[Vargur, Fixture]',
  unknown: [],
};
const solution = { before: { dps: 2000 }, outcomes: [], candidates: 4, abyssals_seen: 0 };

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('the damage solver page', () => {
  it('searches by itself, once there is a budget and once per change', async () => {
    const asked: { budget: { total: number | null }; refit: boolean }[] = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string, init?: RequestInit) => {
        if (url === '/api/fitting/solve') {
          asked.push(JSON.parse(String(init?.body)));
          return Response.json(solution);
        }
        return Response.json(simulation);
      }),
    );
    const screen = await render(SolverPage);
    await screen.getByLabelText('Fit in EFT format').fill('[Vargur, Fixture]');
    await screen.getByRole('button', { name: 'Simulate' }).click();
    // Contracts are tried by default, and those need a budget.
    await expect.element(screen.getByText('Set a budget', { exact: false })).toBeVisible();
    expect(asked).toHaveLength(0);

    await screen.getByLabelText('Max in total').fill('5000000');
    await expect.element(screen.getByText('4 modules and 0 abyssal modules tried.')).toBeVisible();
    expect(asked).toHaveLength(1);
    expect(asked[0].budget.total).toBe(5_000_000);

    await screen.getByRole('checkbox', { name: 'Replace the fitted damage modules' }).click();
    await expect.poll(() => asked.length).toBe(2);
    expect(asked[1].refit).toBe(false);

    // Without the budget there is nothing to ask, and no sets are left standing.
    await screen.getByLabelText('Max in total').fill('');
    await expect.element(screen.getByText('Set a budget', { exact: false })).toBeVisible();
    expect(asked).toHaveLength(2);
  });
});
