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
  const progress = {
    agentId: 'agent-one',
    executionId: 'first',
    profile: 'general',
    instructionSeq: 2,
    state: 'completed',
    elapsedMs: 200,
    queueMs: 30,
    activity: null,
    measurement: null,
    toolCallId: null,
    toolName: null,
    argsDigest: null,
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
        {
          type: 'subagent',
          progress: {
            ...progress,
            state: 'usage',
            activity: 'summary_request',
            measurement: { ...measurement, output: 21 },
          },
        },
        { type: 'subagent', progress },
      ]}
    />
  );
  expect(html).toContain('135 /');
  expect(html).toContain('155 tokens');
  expect(html).toContain('Partial context');
  expect(html).toContain('general');
  expect(html).toContain('completed · 156 tokens');
  expect(html.match(/class="child-run"/g)).toHaveLength(1);
  expect(html).toContain('Cache reads <b>90</b> · writes <b>15</b>');
});
