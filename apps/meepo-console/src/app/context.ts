import type { Me, SpaceView } from '../api/contract.generated';
import { createContext, useContext } from 'react';

const MeContext = createContext<Me | undefined>(undefined);
export const MeProvider = MeContext.Provider;

/** The signed-in user (always available below the identity gate). */
export function useMe(): Me {
  const me = useContext(MeContext);
  if (!me) throw new Error('useMe requires <MeProvider>');
  return me;
}

const SpaceContext = createContext<SpaceView | undefined>(undefined);
export const SpaceProvider = SpaceContext.Provider;

/** The space the current route belongs to. */
export function useSpace(): SpaceView {
  const space = useContext(SpaceContext);
  if (!space) throw new Error('useSpace requires <SpaceProvider>');
  return space;
}
