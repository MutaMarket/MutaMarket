import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  MAX_IGNORED,
  defaultSolveOptions,
  gain,
  groupPicks,
  hasBudget,
  isOver,
  iskBudget,
  ladder,
  needsBudget,
  readIgnored,
  searchTypes,
  showPicks,
  simulateEft,
  solve,
  solveBody,
  toGain,
  toMillionsOfIsk,
  toResource,
  toStat,
  withDrones,
  withIgnored,
  withoutIgnored,
  withSlot,
  withoutDrones,
  withoutExtra,
  type Fit,
  type FitModule,
  type Outcome,
  type Pick,
} from './fitting';

const GYRO = { id: 519, name: 'Gyrostabilizer II' };
const AERATOR = { id: 26046, name: 'Large Projectile Burst Aerator I' };
const HOBGOBLIN = { id: 2456, name: 'Hobgoblin II' };

function module(type = GYRO): FitModule {
  return { type, charge: null, state: 'online', mutation: null, module_id: null };
}

function fit(): Fit {
  return {
    name: 'Fixture',
    ship: { id: 28665, name: 'Vargur' },
    high: [],
    mid: [],
    low: [module(), null],
    rigs: [AERATOR, null],
    subsystems: [],
    drones: [{ type: HOBGOBLIN, count: 5, active: 5 }],
    implants: [],
    boosters: [],
    extra: ['Hail L x2000', 'Unknown Thing'],
  };
}

function pick(overrides: Partial<Pick> = {}): Pick {
  return {
    type: GYRO,
    price: null,
    module_id: null,
    contract_id: null,
    owned: false,
    meta_group_id: 2,
    ...overrides,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('withSlot', () => {
  it('puts a type into a slot and leaves the fit it came from alone', () => {
    const before = fit();
    const after = withSlot(before, 'low', 1, GYRO);
    // Only the type: state and charge are the API's to fill in.
    expect(after.low).toEqual([module(), { type: GYRO }]);
    expect(before.low).toEqual([module(), null]);
    expect(withSlot(before, 'low', 0, null).low).toEqual([null, null]);
  });

  it('keeps rigs as bare types', () => {
    expect(withSlot(fit(), 'rigs', 1, AERATOR).rigs).toEqual([AERATOR, AERATOR]);
    expect(withSlot(fit(), 'rigs', 0, null).rigs).toEqual([null, null]);
  });
});

describe('drones', () => {
  it('adds to the stack of a type or starts one', () => {
    expect(withDrones(fit(), HOBGOBLIN, 5).drones).toEqual([
      { type: HOBGOBLIN, count: 10, active: 5 },
    ]);
    const warrior = { id: 2488, name: 'Warrior II' };
    expect(withDrones(fit(), warrior, 5).drones).toEqual([
      { type: HOBGOBLIN, count: 5, active: 5 },
      { type: warrior, count: 5, active: 5 },
    ]);
    expect(withoutDrones(fit(), 0).drones).toEqual([]);
    expect(withoutExtra(fit(), 0).extra).toEqual(['Unknown Thing']);
  });
});

describe('solveBody', () => {
  it('is the request the API reads, tiers in its order', () => {
    const options = {
      ...defaultSolveOptions(),
      tiers: ['officer', 't2'] as const,
      budgetEach: '750000000.9',
      budgetTotal: ' ',
      owned: true,
      ownedAssetSafety: true,
      drones: false,
    };
    const ignored = [{ id: 1047, name: 'Abyssal Gyrostabilizer' }];
    expect(solveBody(fit(), { ...options, tiers: [...options.tiers] }, ignored)).toEqual({
      fit: fit(),
      tiers: ['t2', 'officer'],
      abyssals: {
        contracts: true,
        owned: true,
        owned_fitted: false,
        owned_asset_safety: true,
        owned_at_estimate: true,
        ignored: [1047],
      },
      budget: { each: 750_000_000, total: null },
      refit: true,
      drones: false,
    });
  });

  it('starts with every tier, contracts on and no budget', () => {
    expect(defaultSolveOptions()).toEqual({
      tiers: ['t1', 'meta', 't2', 'faction', 'storyline', 'deadspace', 'officer', 't2_rigs'],
      contracts: true,
      owned: false,
      ownedFitted: false,
      ownedAssetSafety: false,
      ownedAtEstimate: true,
      budgetEach: '',
      budgetTotal: '',
      refit: true,
      drones: true,
    });
  });
});

describe('the ignore list', () => {
  const first = { id: 1, name: 'Abyssal Gyrostabilizer' };
  const second = { id: 2, name: 'Abyssal Heat Sink' };

  it('holds a module once, newest first, up to what the API takes', () => {
    expect(withIgnored([first], second)).toEqual([second, first]);
    expect(withIgnored([second, first], first)).toEqual([first, second]);
    expect(withoutIgnored([second, first], 2)).toEqual([first]);
    const full = Array.from({ length: MAX_IGNORED }, (_, id) => ({ id: id + 10, name: 'x' }));
    const added = withIgnored(full, first);
    expect(added).toHaveLength(MAX_IGNORED);
    expect(added[0]).toEqual(first);
    expect(added.at(-1)).toEqual(full.at(-2));
  });

  it('reads back what was stored and nothing else', () => {
    expect(readIgnored(JSON.stringify([first, second]))).toEqual([first, second]);
    expect(readIgnored(null)).toEqual([]);
    expect(readIgnored('not json')).toEqual([]);
    expect(readIgnored('{"id":1}')).toEqual([]);
    expect(readIgnored(JSON.stringify([first, null, { id: 'x', name: 'y' }, 3]))).toEqual([first]);
  });
});

describe('iskBudget', () => {
  it('reads whole ISK and takes anything else as no limit', () => {
    expect(iskBudget('')).toBeNull();
    expect(iskBudget('abc')).toBeNull();
    expect(iskBudget('-5')).toBeNull();
    expect(iskBudget('0')).toBe(0);
    expect(iskBudget('1e9')).toBe(1_000_000_000);
    expect(hasBudget(defaultSolveOptions())).toBe(false);
    expect(hasBudget({ ...defaultSolveOptions(), budgetEach: 'abc' })).toBe(false);
    expect(hasBudget({ ...defaultSolveOptions(), budgetEach: '5e8' })).toBe(true);
    expect(hasBudget({ ...defaultSolveOptions(), budgetTotal: '2e9' })).toBe(true);
    // Owed only while contracts are tried.
    expect(needsBudget(defaultSolveOptions())).toBe(true);
    expect(needsBudget({ ...defaultSolveOptions(), contracts: false })).toBe(false);
    expect(needsBudget({ ...defaultSolveOptions(), budgetTotal: '2e9' })).toBe(false);
  });
});

describe('readouts', () => {
  it('formats gains, stats and resources', () => {
    expect(gain(2000, 2500)).toBe(0.25);
    expect(gain(0, 2500)).toBe(0);
    expect(toMillionsOfIsk(9_400_000)).toBe('9.40');
    expect(toMillionsOfIsk(236_000)).toBe('0.24');
    expect(toMillionsOfIsk(1_250_000_000)).toBe('1,250.00');
    expect(toGain(0.3441)).toBe('+34.4%');
    expect(toGain(-0.05)).toBe('-5.0%');
    expect(toGain(0)).toBe('+0.0%');
    expect(toStat(2326.6288)).toBe('2,327');
    expect(toResource({ used: 340.5, output: 750 })).toBe('340.5 / 750');
    expect(toResource({ used: 9222, output: 16125 })).toBe('9,222 / 16,125');
    expect(isOver({ used: 751, output: 750 })).toBe(true);
    expect(isOver({ used: 750, output: 750 })).toBe(false);
  });
});

describe('ladder', () => {
  const set = (dps: number, price: number) => ({ dps, price }) as Outcome;
  const solution = (outcomes: Outcome[]) => ({
    before: { dps: 2000 },
    outcomes,
    candidates: 4,
    abyssals_seen: 0,
  });

  it('compares each set with the next cheaper one, the cheapest with the fit', () => {
    const sets = [set(2500, 900_000_000), set(2400, 400_000_000), set(2100, 10_000_000)];
    expect(ladder(solution(sets))).toEqual([
      { outcome: sets[0], share: 1, perPoint: 5_000_000 },
      { outcome: sets[1], share: 0.96, perPoint: 1_300_000 },
      { outcome: sets[2], share: 0.84, perPoint: 100_000 },
    ]);
  });

  it('has no price for a step that gains nothing or costs nothing', () => {
    expect(ladder(solution([set(1900, 5_000_000)]))[0].perPoint).toBeNull();
    expect(ladder(solution([set(2100, 0)]))[0].perPoint).toBeNull();
    expect(ladder(solution([]))).toEqual([]);
  });
});

describe('groupPicks', () => {
  it('counts market modules of a type and keeps each abyssal module apart', () => {
    const abyssal = { id: 49730, name: 'Abyssal Gyrostabilizer' };
    const first = pick({ type: abyssal, module_id: 1 });
    const second = pick({ type: abyssal, module_id: 2 });
    expect(groupPicks([pick(), first, pick(), second, pick({ type: AERATOR })])).toEqual([
      { pick: pick(), count: 2 },
      { pick: first, count: 1 },
      { pick: second, count: 1 },
      { pick: pick({ type: AERATOR }), count: 1 },
    ]);
    expect(showPicks([pick(), first, pick({ type: AERATOR }), second, pick()])).toEqual([
      { pick: first, count: 1 },
      { pick: second, count: 1 },
      { pick: pick(), count: 2 },
      { pick: pick({ type: AERATOR }), count: 1 },
    ]);
  });
});

describe('calls', () => {
  it('posts the pasted text and hands the answer back', async () => {
    const fetch = vi.fn(async () => Response.json({ fit: fit(), eft: 'x', unknown: [] }));
    vi.stubGlobal('fetch', fetch);
    const result = await simulateEft('[Vargur, x]');
    expect(result).toEqual({ ok: true, data: { fit: fit(), eft: 'x', unknown: [] } });
    expect(fetch).toHaveBeenCalledExactlyOnceWith('/api/fitting/fit', {
      method: 'POST',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: JSON.stringify({ eft: '[Vargur, x]' }),
    });
  });

  it("hands back the API's sentence when it refuses", async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        Response.json({ message: 'That is no ship the simulator knows.' }, { status: 422 }),
      ),
    );
    expect(await simulateEft('[Garmur, x]')).toEqual({
      ok: false,
      message: 'That is no ship the simulator knows.',
    });
  });

  it('has no sentence when the API is not there', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response('Bad Gateway', { status: 502 })),
    );
    expect(await solve(solveBody(fit(), defaultSolveOptions()))).toEqual({
      ok: false,
      message: '',
    });
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new TypeError('offline')));
    expect(await solve(solveBody(fit(), defaultSolveOptions()))).toEqual({
      ok: false,
      message: '',
    });
  });

  it('searches from two letters on', async () => {
    const fetch = vi.fn(async () => Response.json({ data: [GYRO] }));
    vi.stubGlobal('fetch', fetch);
    expect(await searchTypes('low', ' g ')).toEqual([]);
    expect(fetch).not.toHaveBeenCalled();
    expect(await searchTypes('low', ' gyro & co ')).toEqual([GYRO]);
    expect(fetch).toHaveBeenCalledExactlyOnceWith('/api/fitting/types?kind=low&q=gyro+%26+co');
  });
});
