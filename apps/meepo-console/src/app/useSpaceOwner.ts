import { useSpace } from './context';
export function useSpaceOwner(): boolean {
  return useSpace().role === 'owner';
}
