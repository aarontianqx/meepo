import { describe, expect, it } from 'vitest';

import { TOOL_PAYLOAD_BYTES as GENERATED_TOOL_PAYLOAD_BYTES } from '../generated/contract.js';
import { TOOL_PAYLOAD_BYTES } from '../limits.js';

describe('generated contract constants', () => {
  it('match the hand-written constants they will replace', () => {
    expect(GENERATED_TOOL_PAYLOAD_BYTES).toBe(TOOL_PAYLOAD_BYTES);
  });
});
