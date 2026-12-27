import { spawnSync } from 'node:child_process';
const scenarios = ['feishu-thread', 'ticket', 'explore', 'feishu-dm', 'multi-turn', 'schedule'];
const [name = 'all'] = process.argv.slice(2);
if (![...scenarios, 'all', '--update'].includes(name)) {
  console.error('Choose all, ' + scenarios.join(', ') + ' or --update');
  process.exit(1);
}
const result = spawnSync(
  'cargo',
  [
    'test',
    '-q',
    '-p',
    'meepo-e2e',
    '--test',
    'prompt_preview',
    '--',
    '--nocapture',
    '--test-threads=1',
  ],
  {
    env: { ...process.env, MEEPO_PROMPT_PREVIEW: name },
    stdio: 'inherit',
  }
);
process.exitCode = result.status ?? 1;
