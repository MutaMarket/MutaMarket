import { afterEach, describe, expect, it, vi } from 'vitest';
import { t } from './i18n.svelte';
import { openContractFailure, openContractInGame } from './open-contract';
import { notifyError, notifySuccess } from './toast';

vi.mock('./toast', () => ({ notifyError: vi.fn(), notifySuccess: vi.fn() }));

describe('openContractInGame', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.clearAllMocks();
  });

  it('reports success on the redirect the API answers an opened window with', async () => {
    const fetchMock = vi.fn().mockResolvedValue({ ok: false, type: 'opaqueredirect', status: 0 });
    vi.stubGlobal('fetch', fetchMock);
    await openContractInGame(4711);
    expect(fetchMock).toHaveBeenCalledWith('/ui/contract', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ contract_id: 4711 }),
      redirect: 'manual',
    });
    expect(notifySuccess).toHaveBeenCalledWith(
      t('contracts.actionsDropdown.openingTitle'),
      t('contracts.actionsDropdown.openingBody', { id: 4711 }),
    );
    expect(notifyError).not.toHaveBeenCalled();
  });

  it('reports the API message when ESI did not open the window', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(Response.json({ message: 'An error occurred.' }, { status: 502 })),
    );
    await openContractInGame(4711);
    expect(notifyError).toHaveBeenCalledWith(
      t('contracts.openInGame.failedTitle'),
      'An error occurred.',
    );
    expect(notifySuccess).not.toHaveBeenCalled();
  });

  it('asks for nothing without a contract', async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    await openContractInGame(null);
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe('openContractFailure', () => {
  it('surfaces the backend message and grant url of the 403 scope failure', () => {
    expect(
      openContractFailure({
        message: 'You need to grant the "Open Window" ESI scope to open th contract ingame!',
        grant_scope_url:
          'https://login.eveonline.com/v2/oauth/authorize?scope=esi-ui.open_window.v1',
      }),
    ).toEqual({
      message: 'You need to grant the "Open Window" ESI scope to open th contract ingame!',
      grantScopeUrl: 'https://login.eveonline.com/v2/oauth/authorize?scope=esi-ui.open_window.v1',
    });
  });

  it('surfaces a plain message without a grant url', () => {
    expect(openContractFailure({ message: 'The contract window could not be opened.' })).toEqual({
      message: 'The contract window could not be opened.',
      grantScopeUrl: null,
    });
  });

  it('falls back on an unreadable body', () => {
    for (const body of [null, undefined, 'oops', { message: '' }, { grant_scope_url: 42 }]) {
      expect(openContractFailure(body).grantScopeUrl).toBeNull();
      expect(openContractFailure(body).message).toBe(t('contracts.openInGame.failedBody'));
    }
  });
});
