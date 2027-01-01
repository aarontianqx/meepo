import type { SpaceView } from './contract.generated';
import { keys } from './keys';
import { setQueryData } from './query';

export function replaceSpace(updated: SpaceView): void {
  setQueryData<SpaceView[]>(keys.spaces, (cur) =>
    (cur ?? []).map((s) => (s.id === updated.id ? updated : s))
  );
}
