import { renderToStaticMarkup } from 'react-dom/server';
import { it, expect } from 'vitest';
import { UsageDetails } from './UsageDetails';

it('distinguishes the last input from cumulative summary and cache costs', () => {
  const measurement = {
    input: 100,
    output: 20,
    cacheRead: 30,
    cacheWrite: 5,
    estimated: 110,
    window: 4096,
    elapsedMs: 10,
    degraded: false,
    after: null,
  };
  const html = renderToStaticMarkup(
    <UsageDetails
      events={[
        {
          type: 'run_metric',
          activity: 'summary',
          measurement: { ...measurement, after: 80, degraded: true },
        },
        { type: 'run_metric', activity: 'model', measurement },
      ]}
    />
  );
  expect(html).toContain('135 /');
  expect(html).toContain('155 tokens');
  expect(html).toContain('Partial context');
});
