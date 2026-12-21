import { useEffect, useState } from 'react';
import type { SessionItem, SessionPage } from '../../api/contract.generated';
import { api } from '../../api/endpoints';
import { ApiError, enc, errorMessage } from '../../api/client';
import { keys } from '../../api/keys';
import { useQuery, evictResource, invalidate, setQueryData, peekQuery } from '../../api/query';
import { sessionFlavor } from '../../lib/status';
import { sessionName, sessionWhere } from '../../lib/session';

type Filter = { closed: boolean; source: string; search: string };
interface Pages {
  key: string;
  items: SessionItem[];
  more: boolean;
  cursor?: SessionItem;
  error?: string;
  busy?: boolean;
}

export function mergeSessions(
  rows: SessionItem[],
  changes: SessionItem[],
  filter: Filter
): SessionItem[] {
  const map = new Map<string, SessionItem>();
  for (const row of [...rows, ...changes]) {
    if ((map.get(row.id)?.revision ?? -1) > row.revision) continue;
    map.set(row.id, row);
  }
  const needle = filter.search.trim().toLowerCase();
  return [...map.values()]
    .filter(
      (s) =>
        (s.status === 'closed') === filter.closed &&
        (filter.source === 'all' || sessionFlavor(s) === filter.source) &&
        (!needle ||
          `${sessionName(s)} ${sessionWhere(s)} ${s.author ?? ''}`.toLowerCase().includes(needle))
    )
    .sort((a, b) => b.lastActiveAt - a.lastActiveAt || (a.id < b.id ? -1 : a.id === b.id ? 0 : 1));
}

export function useSessions(id: string, filter: Filter) {
  const key = keys.sessions(id) + ':' + JSON.stringify(filter);
  const first = useQuery(key, () => api.listSessions(id, filter), { interval: 60000 });
  const [saved, save] = useState<Pages>();
  const [updates, setUpdates] = useState<{ key: string; rows: SessionItem[] }>();
  const data = first.data;
  const pages = data && saved?.key === key ? saved : undefined;
  const rows = data
    ? mergeSessions(
        [...data.items, ...(pages?.items ?? [])],
        updates?.key === key ? updates.rows : [],
        filter
      )
    : [];
  const cursor = pages?.cursor ?? data?.items.at(-1);
  const more = pages?.more ?? data?.more;
  const load = async () => {
    if (!data || !more || !cursor || pages?.busy) return;
    const old = pages ?? { key, items: data.items, more, cursor };
    save({ ...old, busy: true, error: undefined });
    try {
      const next = await api.listSessions(id, filter, cursor);
      if (!peekQuery<SessionPage>(key)) return;
      save((current) =>
        current?.key !== key
          ? current
          : {
              key,
              items: [...old.items, ...next.items],
              cursor: next.items.at(-1),
              more: next.more,
            }
      );
    } catch (e) {
      if (e instanceof ApiError && [401, 403, 404].includes(e.status)) {
        save(undefined);
        evictResource(key);
        void first.refresh();
        return;
      }
      save((current) =>
        current?.key !== key ? current : { ...old, busy: false, error: errorMessage(e) }
      );
    }
  };
  const ready = Boolean(data);
  useEffect(() => {
    save(undefined);
    setUpdates(undefined);
    if (!ready) return;
    let seq = peekQuery<SessionPage>(key)?.revision ?? 0;
    let stopped = false;
    let socket: WebSocket | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const connect = async () => {
      try {
        const { token } = await api.sessionListToken(id);
        if (stopped) return;
        const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
        socket = new WebSocket(
          `${scheme}//${location.host}/ws/console/${enc(token)}?afterSeq=${seq}`
        );
        socket.onmessage = (e) => {
          if (stopped) return;
          const row = JSON.parse(e.data as string) as SessionItem;
          if (row.spaceId !== id || row.revision <= seq) return;
          seq = row.revision;
          setUpdates((prev) => ({
            key,
            rows: [...(prev?.key === key ? prev.rows.filter((s) => s.id !== row.id) : []), row],
          }));
          const detail = peekQuery<SessionItem>(keys.session(row.id));
          if (detail && detail.revision < row.revision)
            setQueryData(keys.session(row.id), () => row);
        };
        socket.onclose = (e) => {
          if (stopped) return;
          if (e.code === 1008) {
            evictResource(key);
            setUpdates(undefined);
            save(undefined);
            invalidate(keys.spaces);
          }
          invalidate(key);
          timer = setTimeout(() => void connect(), 2000);
        };
      } catch (e) {
        if (stopped) return;
        if (e instanceof ApiError && [401, 403, 404].includes(e.status)) {
          setUpdates(undefined);
          save(undefined);
          evictResource(key);
          invalidate(key);
        }
        timer = setTimeout(() => void connect(), 4000);
      }
    };
    void connect();
    return () => {
      stopped = true;
      socket?.close();
      clearTimeout(timer);
    };
  }, [id, key, ready]);
  return { first, rows, more, load, busy: pages?.busy, error: pages?.error };
}
