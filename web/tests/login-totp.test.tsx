import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createMemoryHistory, createRouter, RouterProvider } from '@tanstack/react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api, ApiError } from '../src/api/client';
import { routeTree } from '../src/routeTree.gen';

vi.mock('../styles/index.css', () => ({}));

function renderLogin() {
  const router = createRouter({
    routeTree,
    history: createMemoryHistory({ initialEntries: ['/login'] }),
    defaultPendingMinMs: 0,
  });
  render(<RouterProvider router={router} />);
  return router;
}

describe('Login 2FA (TOTP) flow', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(window, 'scrollTo').mockImplementation(() => {});
    vi.spyOn(api, 'me').mockRejectedValue(new ApiError(401, 'unauthorized'));
    vi.spyOn(api, 'onboardingStatus').mockResolvedValue({ onboarding_required: false });
    vi.spyOn(api, 'listServers').mockResolvedValue([]);
    vi.spyOn(api, 'hostCapacity').mockResolvedValue({
      runtime: 'docker',
      cpu_cores: 4,
      memory_total_bytes: 8 * 1024 ** 3,
      usage: null,
      disk: null,
    });
  });

  afterEach(() => {
    window.localStorage.clear();
  });

  it('collects email first, shows method buttons, and prompts for 6-digit code on totp_required', async () => {
    vi.spyOn(api, 'loginMethods').mockResolvedValue({ password: true, passwordless_totp: false });
    const loginSpy = vi
      .spyOn(api, 'login')
      .mockRejectedValueOnce(
        new ApiError(
          401,
          'two-factor authentication code required',
          'two-factor authentication code required',
          'totp_required',
        ),
      )
      .mockResolvedValueOnce({
        id: 'user-1',
        email: 'admin@example.com',
        role: 'administrator',
        permissions: ['servers.view'],
        all_servers: true,
        server_ids: [],
        disabled: false,
      });

    const user = userEvent.setup();
    const router = renderLogin();

    await user.type(await screen.findByLabelText('Email'), 'admin@example.com');
    await user.click(screen.getByRole('button', { name: /continue/i }));

    await user.type(await screen.findByLabelText('Password'), 'password123');
    expect(screen.queryByRole('button', { name: /passkey/i })).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Sign in' }));
    const totpInput = await screen.findByLabelText('Authenticator code');
    expect(totpInput).toBeVisible();

    await user.type(totpInput, '654321');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));

    await waitFor(() => expect(loginSpy).toHaveBeenCalledTimes(2));
    expect(loginSpy).toHaveBeenNthCalledWith(1, 'admin@example.com', 'password123', undefined);
    expect(loginSpy).toHaveBeenNthCalledWith(2, 'admin@example.com', 'password123', '654321');
    await waitFor(() => expect(router.state.location.pathname).toBe('/dashboard'));
  });

  it('lets passwordless 2FA accounts choose 2FA Code login after entering email', async () => {
    vi.spyOn(api, 'loginMethods').mockResolvedValue({ password: true, passwordless_totp: true });
    const loginSpy = vi.spyOn(api, 'login').mockResolvedValueOnce({
      id: 'user-1',
      email: 'admin@example.com',
      role: 'administrator',
      permissions: ['servers.view'],
      all_servers: true,
      server_ids: [],
      disabled: false,
    });

    const user = userEvent.setup();
    const router = renderLogin();

    await user.type(await screen.findByLabelText('Email'), 'admin@example.com');
    await user.click(screen.getByRole('button', { name: /continue/i }));

    const totpMethodBtn = await screen.findByRole('button', { name: /2FA Code/i });
    await user.click(totpMethodBtn);

    const totpInput = await screen.findByLabelText('Authenticator code');
    await user.type(totpInput, '123456');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));

    await waitFor(() => expect(loginSpy).toHaveBeenCalledWith('admin@example.com', '', '123456'));
    await waitFor(() => expect(router.state.location.pathname).toBe('/dashboard'));
  });
});
