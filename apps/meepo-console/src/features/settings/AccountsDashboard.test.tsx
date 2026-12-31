import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import type { Dashboard } from '../../api/contract.generated';
import { ConfirmProvider } from '../../ui/Modal';
import { AccountsDashboard } from './AccountsDashboard';

function render(admin: boolean, authorized: boolean): string {
  const machine = { name: 'worker', adapters: { docs: ['docs-cli'] } };
  const data: Dashboard = {
    space: 'Sandbox',
    workers: [machine, machine],
    audit: [],
    pending: [],
    providers: [
      {
        id: 'files',
        name: 'Files',
        channel: null,
        oauth: false,
        allowExec: false,
        description: 'Find files.',
      },
      {
        id: 'docs',
        name: 'Docs',
        channel: 'feishu',
        oauth: true,
        allowExec: false,
        description: null,
      },
    ],
    bindings: [
      {
        provider: 'docs',
        connection: authorized ? 'selected' : null,
        exec: false,
        policy: { enabled: true, allowShared: false, automationOnly: true, allowExec: false },
      },
    ],
    connections: [{ id: 'selected', provider: 'docs', label: 'Editor' }],
  };
  return renderToStaticMarkup(
    <ConfirmProvider>
      <AccountsDashboard
        data={data}
        admin={admin}
        busy={false}
        error=''
        refresh={() => Promise.resolve()}
      />
    </ConfirmProvider>
  );
}

describe('account dashboard', () => {
  it('puts grants first, summarizes repeated hosts and collapses account changes', () => {
    const html = render(false, true);
    expect(html.indexOf('Authorized for Sandbox')).toBeLessThan(html.indexOf('Available services'));
    expect(html).toContain('Manage access');
    expect(html).toContain('2 workers');
    expect(html.match(/docs-cli/g)).toHaveLength(1);
    expect(html).not.toContain('Reconnect');
    expect(html).not.toContain('password');
  });
  it('distinguishes a saved account from permission to use it', () => {
    const html = render(false, false);
    expect(html).toContain('Authorize for Sandbox');
    expect(html).not.toContain('Authorized for Sandbox');
    expect(html).toContain('Remove from all spaces');
  });
  it('keeps OAuth personal and shows configuration only to managers', () => {
    expect(render(true, false)).toContain('Enable in this space');
    expect(render(true, false)).not.toContain('Allow a shared account');
    expect(render(false, true)).not.toContain('Enable in this space');
  });
});
