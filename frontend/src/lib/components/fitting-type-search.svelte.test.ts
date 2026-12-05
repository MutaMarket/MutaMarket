import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { userEvent } from 'vitest/browser';

import FittingTypeSearch from './fitting-type-search.svelte';

const GYROS = [
  { id: 520, name: 'Gyrostabilizer I' },
  { id: 519, name: 'Gyrostabilizer II' },
];

function stubSearch(found: { id: number; name: string }[]) {
  const fetch = vi.fn(async () => Response.json({ data: found }));
  vi.stubGlobal('fetch', fetch);
  return fetch;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('fitting-type-search.svelte', () => {
  it('asks for what the slot takes and hands the picked type back', async () => {
    const fetch = stubSearch(GYROS);
    const onpick = vi.fn();
    const screen = await render(FittingTypeSearch, {
      props: { kind: 'low', label: 'Search for a module', onpick },
    });
    const field = screen.getByRole('searchbox', { name: 'Search for a module' });

    // One letter is no search.
    await field.fill('g');
    await field.fill('gyro');
    await screen.getByRole('button', { name: 'Gyrostabilizer II' }).click();

    expect(fetch).toHaveBeenCalledExactlyOnceWith('/api/fitting/types?kind=low&q=gyro');
    expect(onpick).toHaveBeenCalledExactlyOnceWith({ id: 519, name: 'Gyrostabilizer II' });
    // The field is ready for the next pick.
    await expect.element(field).toHaveValue('');
    expect(screen.container.querySelectorAll('li')).toHaveLength(0);
  });

  it('takes the first result on Enter and cancels on Escape', async () => {
    stubSearch(GYROS);
    const onpick = vi.fn();
    const oncancel = vi.fn();
    const screen = await render(FittingTypeSearch, {
      props: { kind: 'low', label: 'Search for a module', onpick, oncancel },
    });
    await screen.getByRole('searchbox').fill('gyro');
    await expect.element(screen.getByRole('button', { name: 'Gyrostabilizer I' })).toBeVisible();
    await userEvent.keyboard('{Enter}');
    expect(onpick).toHaveBeenCalledExactlyOnceWith({ id: 520, name: 'Gyrostabilizer I' });

    await userEvent.keyboard('{Escape}');
    expect(oncancel).toHaveBeenCalledOnce();
  });

  it('says so when nothing is found', async () => {
    stubSearch([]);
    const screen = await render(FittingTypeSearch, {
      props: { kind: 'low', label: 'Search for a module', onpick: vi.fn() },
    });
    await screen.getByRole('searchbox').fill('zzz');
    await expect.element(screen.getByText('Nothing found')).toBeVisible();
  });
});
