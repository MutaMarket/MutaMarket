// The fitting simulator's client side: the JSON shapes of
// /api/fitting/* (pinned by tests/integration/fitting.rs), the calls,
// and the pure helpers the page edits a fit with. The fit lives in the
// page; every edit goes back to the API, which answers with the fit
// filled up to the hull's slots and its numbers.

export interface TypeRef {
  id: number;
  name: string;
}

export type ModuleState = 'offline' | 'online' | 'active';

export interface MutationView {
  base: TypeRef;
  mutaplasmid: TypeRef;
  attributes: { id: number; value: number }[];
}

export interface FitModule {
  type: TypeRef;
  charge: TypeRef | null;
  state: ModuleState;
  mutation: MutationView | null;
  /** The MutaMarket module an abyssal one is, when it came from the market. */
  module_id: number | null;
}

export interface FitDrones {
  type: TypeRef;
  count: number;
  active: number;
}

export interface Fit {
  name: string;
  ship: TypeRef;
  high: (FitModule | null)[];
  mid: (FitModule | null)[];
  low: (FitModule | null)[];
  rigs: (TypeRef | null)[];
  subsystems: TypeRef[];
  drones: FitDrones[];
  implants: TypeRef[];
  boosters: TypeRef[];
  /** Lines carried along without being simulated: cargo, and items the simulator does not know. */
  extra: string[];
}

export interface Slots {
  used: number;
  total: number;
}

export interface Resource {
  used: number;
  output: number;
}

export interface FitStats {
  slots: Record<
    'high' | 'mid' | 'low' | 'rig' | 'subsystem' | 'turret' | 'launcher' | 'drones',
    Slots
  >;
  resources: Record<
    'cpu' | 'powergrid' | 'calibration' | 'drone_bandwidth' | 'drone_bay',
    Resource
  >;
  damage: { dps: number; weapon_dps: number; drone_dps: number; volley: number };
  ehp: number;
  problems: string[];
}

export interface Simulation {
  fit: Fit;
  stats: FitStats;
  eft: string;
  /** Lines of the pasted text that name nothing the simulator knows. */
  unknown: string[];
}

export interface Pick {
  type: TypeRef;
  price: number | null;
  module_id: number | null;
  contract_id: number | null;
  owned: boolean;
  /** The type's meta group; an abyssal module's is its base type's. */
  meta_group_id: number | null;
}

export interface Outcome {
  dps: number;
  cpu: Resource;
  powergrid: Resource;
  calibration: Resource;
  /** What the picks with a price cost together. */
  price: number;
  /** Whether every pick has a price. */
  priced: boolean;
  modules: Pick[];
  rigs: Pick[];
  fit: Fit;
  eft: string;
}

export interface Solution {
  before: { dps: number };
  /** The best set, then cheaper ones, each the best at its price. */
  outcomes: Outcome[];
  candidates: number;
  abyssals_seen: number;
}

/** The racks of modules the page edits slot by slot. */
export const RACKS = ['high', 'mid', 'low', 'rigs'] as const;
export type Rack = (typeof RACKS)[number];

/** What the type search is asked for per rack. */
export const RACK_SEARCH_KIND = { high: 'high', mid: 'mid', low: 'low', rigs: 'rig' } as const;
export type SearchKind = (typeof RACK_SEARCH_KIND)[Rack] | 'drone' | 'charge';

/** The fewest letters the API searches for. */
export const SEARCH_MIN_LENGTH = 2;

/** The kinds of market module the solver can be held to, in the API's names. */
export const SEARCH_TIERS = [
  't1',
  'meta',
  't2',
  'faction',
  'storyline',
  'deadspace',
  'officer',
  't2_rigs',
] as const;
export type SearchTier = (typeof SEARCH_TIERS)[number];

export interface SolveOptions {
  tiers: SearchTier[];
  contracts: boolean;
  owned: boolean;
  /** Own modules fitted to a ship count too. */
  ownedFitted: boolean;
  /** Own modules in asset safety count too. */
  ownedAssetSafety: boolean;
  /** Own modules cost their estimated value instead of nothing. */
  ownedAtEstimate: boolean;
  /** ISK as typed; empty is no limit. */
  budgetEach: string;
  budgetTotal: string;
  refit: boolean;
  /** Count the drones' damage; without it the search is for the weapons alone. */
  drones: boolean;
}

export function defaultSolveOptions(): SolveOptions {
  return {
    tiers: [...SEARCH_TIERS],
    contracts: true,
    owned: false,
    ownedFitted: false,
    ownedAssetSafety: false,
    ownedAtEstimate: true,
    budgetEach: '',
    budgetTotal: '',
    refit: true,
    drones: true,
  };
}

/** A typed ISK amount in whole ISK; null when empty or no amount. */
export function iskBudget(text: string): number | null {
  if (text.trim() === '') {
    return null;
  }
  const amount = Number(text);
  return Number.isFinite(amount) && amount >= 0 ? Math.floor(amount) : null;
}

/** Whether the search is held to a budget, per module or in total. */
export function hasBudget(options: SolveOptions): boolean {
  return iskBudget(options.budgetEach) !== null || iskBudget(options.budgetTotal) !== null;
}

/** Whether a budget is still owed before the page searches: one is asked for whenever abyssal
 * modules on contracts are tried, since the best of those cost more than anyone means to pay. */
export function needsBudget(options: SolveOptions): boolean {
  return options.contracts && !hasBudget(options);
}

/** An abyssal module the solver is told to leave out, with the name it is listed under. */
export interface Ignored {
  id: number;
  name: string;
}

/** How many modules the API lets a search leave out. */
export const MAX_IGNORED = 500;

/** Where the ignore list is kept between visits. */
export const IGNORED_STORAGE_KEY = 'fitting-ignored';

/** The list with a module added: once, newest first, the oldest dropped past the API's limit. */
export function withIgnored(list: Ignored[], module: Ignored): Ignored[] {
  return [module, ...list.filter((other) => other.id !== module.id)].slice(0, MAX_IGNORED);
}

export function withoutIgnored(list: Ignored[], id: number): Ignored[] {
  return list.filter((other) => other.id !== id);
}

/** The stored ignore list; empty when there is none or it does not read as one. */
export function readIgnored(stored: string | null): Ignored[] {
  try {
    const list: unknown = JSON.parse(stored ?? '[]');
    return Array.isArray(list)
      ? list.filter(
          (entry): entry is Ignored =>
            typeof entry?.id === 'number' && typeof entry?.name === 'string',
        )
      : [];
  } catch {
    return [];
  }
}

/** The body of POST /api/fitting/solve. */
export function solveBody(fit: Fit, options: SolveOptions, ignored: Ignored[] = []) {
  return {
    fit,
    tiers: SEARCH_TIERS.filter((tier) => options.tiers.includes(tier)),
    abyssals: {
      contracts: options.contracts,
      owned: options.owned,
      owned_fitted: options.ownedFitted,
      owned_asset_safety: options.ownedAssetSafety,
      owned_at_estimate: options.ownedAtEstimate,
      ignored: ignored.map((module) => module.id),
    },
    budget: { each: iskBudget(options.budgetEach), total: iskBudget(options.budgetTotal) },
    refit: options.refit,
    drones: options.drones,
  };
}

export type SolveBody = ReturnType<typeof solveBody>;

/** The fit with one slot of a rack set to a type, or emptied. */
export function withSlot(fit: Fit, rack: Rack, index: number, type: TypeRef | null): Fit {
  if (rack === 'rigs') {
    return { ...fit, rigs: fit.rigs.map((rig, i) => (i === index ? type : rig)) };
  }
  // State and charge are the API's to fill in for a new module.
  const module = type === null ? null : ({ type } as FitModule);
  return { ...fit, [rack]: fit[rack].map((fitted, i) => (i === index ? module : fitted)) };
}

/** The fit with a stack of drones added, onto the stack of its type if there is one. */
export function withDrones(fit: Fit, type: TypeRef, count: number): Fit {
  if (fit.drones.some((stack) => stack.type.id === type.id)) {
    return {
      ...fit,
      drones: fit.drones.map((stack) =>
        stack.type.id === type.id ? { ...stack, count: stack.count + count } : stack,
      ),
    };
  }
  return { ...fit, drones: [...fit.drones, { type, count, active: count }] };
}

export function withoutDrones(fit: Fit, index: number): Fit {
  return { ...fit, drones: fit.drones.filter((_, i) => i !== index) };
}

export function withoutExtra(fit: Fit, index: number): Fit {
  return { ...fit, extra: fit.extra.filter((_, i) => i !== index) };
}

/** How much more `after` is than `before`, as a share; 0 from nothing. */
export function gain(before: number, after: number): number {
  return before > 0 ? (after - before) / before : 0;
}

/** A set and where it stands among the others. */
export interface Step {
  outcome: Outcome;
  /** Its damage as a share of the best set's. */
  share: number;
  /** What each DPS costs, in ISK, over the next cheaper set; for the cheapest, over the fit as it
   * was. Null when nothing is gained or nothing costs more. */
  perPoint: number | null;
}

/** The solver's sets, best first, each compared with the next cheaper one. */
export function ladder(solution: Solution): Step[] {
  const { before, outcomes } = solution;
  const best = outcomes[0]?.dps ?? 0;
  return outcomes.map((outcome, index) => {
    const below = outcomes[index + 1] ?? { dps: before.dps, price: 0 };
    const more = outcome.dps - below.dps;
    const cost = outcome.price - below.price;
    return {
      outcome,
      share: best > 0 ? outcome.dps / best : 0,
      perPoint: more > 0 && cost > 0 ? cost / more : null,
    };
  });
}

const intlMillions = new Intl.NumberFormat('en-US', {
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});

/** ISK in millions, always: "9.40", "0.24", "1,250.00". One unit down a column, so the figures
 * compare at a glance; the column's header names it. */
export function toMillionsOfIsk(value: number): string {
  return intlMillions.format(value / 1_000_000);
}

/** "+34.4%" */
export function toGain(share: number): string {
  const percent = Math.round(share * 1000) / 10;
  return `${percent >= 0 ? '+' : ''}${percent.toFixed(1)}%`;
}

const intlStat = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0 });
const intlResource = new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 });

/** A damage or hit point figure, whole and grouped: "2,327". */
export function toStat(value: number): string {
  return intlStat.format(value);
}

/** "340.5 / 750" */
export function toResource(resource: Resource): string {
  return `${intlResource.format(resource.used)} / ${intlResource.format(resource.output)}`;
}

export function isOver(resource: Resource): boolean {
  return resource.used > resource.output;
}

/** The same picks side by side as one line: "2x Gyrostabilizer II". */
export function groupPicks(picks: Pick[]): { pick: Pick; count: number }[] {
  const groups: { pick: Pick; count: number }[] = [];
  for (const pick of picks) {
    const same = groups.find(
      (group) =>
        group.pick.module_id === null &&
        pick.module_id === null &&
        group.pick.type.id === pick.type.id,
    );
    if (same) {
      same.count += 1;
    } else {
      groups.push({ pick, count: 1 });
    }
  }
  return groups;
}

/** A set's picks for show: grouped, the abyssal modules first, since their cards are the tall ones. */
export function showPicks(outcome: Pick[]): { pick: Pick; count: number }[] {
  const groups = groupPicks(outcome);
  return [
    ...groups.filter((group) => group.pick.module_id !== null),
    ...groups.filter((group) => group.pick.module_id === null),
  ];
}

/** What a call came back with: the answer, or the API's sentence why not. */
export type Answer<T> = { ok: true; data: T } | { ok: false; message: string };

async function answer<T>(response: Response): Promise<Answer<T>> {
  const body: unknown = await response.json().catch(() => null);
  if (response.ok && body !== null) {
    return { ok: true, data: body as T };
  }
  const message = (body as { message?: unknown } | null)?.message;
  return { ok: false, message: typeof message === 'string' ? message : '' };
}

function post<T>(path: string, body: unknown): Promise<Answer<T>> {
  return fetch(path, {
    method: 'POST',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify(body),
  }).then(answer<T>, () => ({ ok: false, message: '' }));
}

export function simulateEft(eft: string): Promise<Answer<Simulation>> {
  return post('/api/fitting/fit', { eft });
}

export function simulateFit(fit: Fit): Promise<Answer<Simulation>> {
  return post('/api/fitting/fit', { fit });
}

export function solve(body: SolveBody): Promise<Answer<Solution>> {
  return post('/api/fitting/solve', body);
}

/** Types a slot takes whose names hold `query`; nothing below the API's minimum. */
export async function searchTypes(kind: SearchKind, query: string): Promise<TypeRef[]> {
  if (query.trim().length < SEARCH_MIN_LENGTH) {
    return [];
  }
  const params = new URLSearchParams({ kind, q: query.trim() });
  try {
    const response = await fetch(`/api/fitting/types?${params}`);
    const body = (await response.json()) as { data?: TypeRef[] };
    return response.ok ? (body.data ?? []) : [];
  } catch {
    return [];
  }
}
