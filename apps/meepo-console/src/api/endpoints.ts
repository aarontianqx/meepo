import type { WindowInfo, WindowChange, Handover } from './contract.generated';
/** Typed wrappers for every control-plane endpoint the console uses. */

import type {
  AbortResponse,
  BindingInput,
  ExtensionView,
  EventSource,
  EventUpdate,
  BindChatsResponse,
  Channel,
  ChannelInput,
  ChannelPatch,
  DeleteMemoryResponse,
  DeleteResponse,
  EnrollmentRecord,
  HealthStatus,
  Instructions,
  IssueBody,
  IssuedEnrollment,
  Me,
  MemoryEntry,
  MemoryMetadata,
  MemorySearchHit,
  MemoryWindow,
  MemoryWriteInput,
  ModelChoice,
  ModelInput,
  ModelOption,
  NewSpace,
  NewTicket,
  PostedTurn,
  ProviderInput,
  ProviderKeyInput,
  ProviderView,
  RemoveMemberResponse,
  RevokeResponse,
  RunView,
  RunActivity,
  Schedule,
  ScheduleBody,
  ScheduleChangeBody,
  ScheduleItem,
  Session,
  SessionEvent,
  SessionItem,
  SessionPage,
  SpaceOverview,
  RetrievalChange,
  RetrievalSettings,
  SpaceMember,
  SpaceUpdate,
  SpaceUsage,
  SpaceView,
  Ticket,
  TicketAttempt,
  TokenResponse,
  TransferOwnerResponse,
  WorkerNode,
  MaintenanceChange,
} from './contract.generated';
import { enc, request } from './client';

const space = (id: string): string => `/api/spaces/${enc(id)}`;

export const api = {
  health: () => request<HealthStatus>('GET', '/healthz'),
  me: () => request<Me>('GET', '/api/me'),

  // Spaces
  listSpaces: () => request<SpaceView[]>('GET', '/api/spaces'),
  getSpace: (id: string) => request<SpaceView>('GET', space(id)),
  createSpace: (input: NewSpace) => request<SpaceView>('POST', '/api/spaces', input),
  updateSpace: (id: string, input: SpaceUpdate) => request<SpaceView>('PATCH', space(id), input),
  deleteSpace: (id: string) => request<DeleteResponse>('DELETE', space(id)),
  updateSpaceModel: (id: string, model: ModelChoice | undefined) =>
    request<SpaceView>('PUT', `${space(id)}/model`, { model }),
  switchBinding: (id: string, workerId: string) =>
    request<SpaceView>('POST', `${space(id)}/binding`, { workerId }),
  spaceUsage: (id: string) => request<SpaceUsage>('GET', `${space(id)}/usage`),
  extensions: (id: string) => request<ExtensionView>('GET', space(id) + '/extensions'),
  eventSources: (id: string) => request<EventSource[]>('GET', space(id) + '/event-sources'),
  updateSource: (id: string, input: EventUpdate) =>
    request<EventSource[]>('PUT', space(id) + '/event-sources', input),
  bindExtension: (id: string, input: BindingInput) =>
    request<ExtensionView>('PUT', space(id) + '/extensions', input),
  spaceChannels: (id: string) => request<Channel[]>('GET', `${space(id)}/channels`),
  bindChats: (id: string, channelId: string, chatIds: string[]) =>
    request<BindChatsResponse>('PUT', `${space(id)}/channels/${enc(channelId)}/chats`, { chatIds }),
  issueWebhookToken: (id: string) => request<TokenResponse>('POST', `${space(id)}/webhook-token`),
  revokeWebhookToken: (id: string) =>
    request<RevokeResponse>('DELETE', `${space(id)}/webhook-token`),

  // Members
  retrieval: (id: string) => request<RetrievalSettings>('GET', `${space(id)}/retrieval`),
  changeRetrieval: (id: string, body: RetrievalChange) =>
    request<RetrievalSettings>('POST', `${space(id)}/retrieval`, body),
  listMembers: (id: string) => request<SpaceMember[]>('GET', `${space(id)}/members`),
  addMember: (id: string, userId: string) =>
    request<SpaceMember>('POST', `${space(id)}/members`, { userId }),
  membership: (id: string, userId: string, action: 'member' | 'operator' | 'suspend' | 'restore') =>
    request<{ updated: boolean }>('POST', `${space(id)}/members/${enc(userId)}`, { action }),
  removeMember: (id: string, userId: string) =>
    request<RemoveMemberResponse>('DELETE', `${space(id)}/members/${enc(userId)}`),
  transferOwner: (id: string, userId: string) =>
    request<TransferOwnerResponse>('POST', `${space(id)}/owner`, { userId }),

  // Workers and enrollment
  stopProcess: (id: string, process: string, spaceId?: string) =>
    request<WorkerNode>(
      'POST',
      `/api/workers/${enc(id)}/processes/${enc(process)}/stop${spaceId ? `?spaceId=${enc(spaceId)}` : ''}`
    ),
  maintainWorker: (id: string, body: MaintenanceChange) =>
    request<WorkerNode>('POST', `/api/workers/${enc(id)}/maintenance`, body),
  listWorkers: (spaceId?: string) =>
    request<WorkerNode[]>('GET', spaceId ? `/api/workers?spaceId=${enc(spaceId)}` : '/api/workers'),
  listEnrollments: (spaceId: string) =>
    request<EnrollmentRecord[]>('GET', `/api/enrollments?spaceId=${enc(spaceId)}`),
  /** Every token the caller issued, in any space. */
  listMyEnrollments: () => request<EnrollmentRecord[]>('GET', '/api/enrollments'),
  /** Lets the worker behind a token serve one more space, without restarting it. */
  addEnrollmentSpace: (id: string, spaceId: string) =>
    request<EnrollmentRecord>('POST', `/api/enrollments/${enc(id)}/spaces`, { spaceId }),
  issueEnrollment: (input: IssueBody) =>
    request<IssuedEnrollment>('POST', '/api/enrollments', input),
  revokeEnrollment: (id: string) =>
    request<RevokeResponse>('POST', `/api/enrollments/${enc(id)}/revoke`),

  openSession: (spaceId: string, personal: boolean) =>
    request<Session>('POST', '/api/sessions', { spaceId, private: personal }),
  // Sessions
  overview: (id: string) => request<SpaceOverview>('GET', `/api/spaces/${enc(id)}/overview`),
  sessionListToken: (id: string) =>
    request<TokenResponse>('POST', `/api/spaces/${enc(id)}/session-stream-token`),
  windows: (space: string) => request<WindowInfo[]>('GET', `/api/spaces/${enc(space)}/windows`),
  changeWindow: (space: string, w: WindowInfo, change: WindowChange) =>
    request<WindowInfo[]>(
      'POST',
      `/api/spaces/${enc(space)}/windows/${enc(w.id)}/${w.revision}`,
      change
    ),
  transfer: (id: string, body: Handover) =>
    request<Schedule>('POST', `/api/schedules/${enc(id)}/transfer`, body),
  listSessions: (
    id: string,
    filter: { closed?: boolean; source?: string; search?: string } = {},
    cursor?: SessionItem
  ) => {
    const query = new URLSearchParams({
      spaceId: id,
      closed: String(filter.closed ?? false),
      source: filter.source ?? 'all',
      search: filter.search ?? '',
    });
    if (cursor) {
      query.set('before', String(cursor.lastActiveAt));
      query.set('afterId', cursor.id);
    }
    return request<SessionPage>('GET', `/api/sessions?${query}`);
  },
  getSession: (id: string) => request<SessionItem>('GET', `/api/sessions/${enc(id)}`),
  sessionEvents: (id: string, afterSeq: number) =>
    request<SessionEvent[]>('GET', `/api/sessions/${enc(id)}/events?afterSeq=${afterSeq}`),
  runActivity: (id: string) => request<RunActivity[]>('GET', `/api/runs/${enc(id)}/activity`),
  sessionRuns: (id: string) => request<RunView[]>('GET', `/api/sessions/${enc(id)}/runs`),
  streamToken: (id: string) =>
    request<TokenResponse>('POST', `/api/sessions/${enc(id)}/stream-token`),
  sendMailbox: (id: string, content: string, syncReply: boolean) =>
    request<PostedTurn>('POST', `/api/sessions/${enc(id)}/mailbox`, { content, syncReply }),
  abortRun: (sessionId: string, runId: string) =>
    request<AbortResponse>('POST', `/api/sessions/${enc(sessionId)}/runs/${enc(runId)}/abort`),
  closeSession: (id: string) => request<Session>('POST', `/api/sessions/${enc(id)}/close`),

  // Tickets
  listTickets: (spaceId?: string) =>
    request<Ticket[]>('GET', spaceId ? `/api/tickets?spaceId=${enc(spaceId)}` : '/api/tickets'),
  getTicket: (id: string) => request<Ticket>('GET', `/api/tickets/${enc(id)}`),
  ticketRuns: (id: string) => request<TicketAttempt[]>('GET', `/api/tickets/${enc(id)}/runs`),
  createTicket: (input: NewTicket) => request<Ticket>('POST', '/api/tickets', input),
  ticketAction: (id: string, action: 'cancel' | 'requeue' | 'abandon') =>
    request<Ticket>('POST', `/api/tickets/${enc(id)}/${action}`),

  // Schedules
  listSchedules: (spaceId: string) =>
    request<ScheduleItem[]>('GET', `/api/schedules?spaceId=${enc(spaceId)}`),
  createSchedule: (input: ScheduleBody) => request<Schedule>('POST', '/api/schedules', input),
  changeSchedule: (id: string, input: ScheduleChangeBody) =>
    request<Schedule>('PATCH', '/api/schedules/' + enc(id), input),
  cancelSchedule: (id: string) => request<Schedule>('POST', `/api/schedules/${enc(id)}/cancel`),

  // Memory
  listMemory: async (spaceId: string) => {
    const entries = new Map<string, MemoryMetadata>();
    for (let cursor = 0; ; cursor += 500) {
      const page = await request<MemoryMetadata[]>(
        'GET',
        `/api/memory?spaceId=${enc(spaceId)}&limit=500&cursor=${cursor}`
      );
      for (const entry of page) entries.set(entry.path, entry);
      if (page.length < 500) return [...entries.values()];
    }
  },
  searchMemory: (spaceId: string, query: string) =>
    request<MemorySearchHit[]>(
      'GET',
      `/api/memory/search?spaceId=${enc(spaceId)}&q=${enc(query)}&limit=50`
    ),
  /** Reads a full entry, following byte-window pagination until the body is complete. */
  readMemory: async (spaceId: string, path: string): Promise<MemoryEntry> => {
    const url = (offset: number): string =>
      `/api/memory/${path.split('/').map(enc).join('/')}?spaceId=${enc(spaceId)}&offset=${offset}`;
    const first = await request<MemoryWindow>('GET', url(0));
    let content = first.content;
    let offset = first.nextOffset;
    while (offset < first.totalBytes) {
      const next = await request<MemoryWindow>('GET', url(offset));
      if (next.revision !== first.revision)
        throw new Error('The entry changed while loading. Reload it to continue.');
      if (next.nextOffset <= offset) throw new Error('Memory read did not advance');
      content += next.content;
      offset = next.nextOffset;
    }
    const { offset: _offset, nextOffset: _next, totalBytes: _total, ...entry } = first;
    return { ...entry, content };
  },
  writeMemory: (spaceId: string, path: string, body: MemoryWriteInput) =>
    request<MemoryMetadata>(
      'PUT',
      `/api/memory/${path.split('/').map(enc).join('/')}?spaceId=${enc(spaceId)}`,
      body
    ),
  deleteMemory: (spaceId: string, path: string, revision: number) =>
    request<DeleteMemoryResponse>(
      'DELETE',
      `/api/memory/${path.split('/').map(enc).join('/')}?spaceId=${enc(spaceId)}&expected_revision=${revision}`
    ),

  // Global registries (admin)
  modelOptions: () => request<ModelOption[]>('GET', '/api/model-options'),
  spaceProviders: (id: string) => request<ProviderView[]>('GET', `${space(id)}/providers`),
  saveProviderKey: (id: string, provider: string, input: ProviderKeyInput) =>
    request<boolean>('PUT', `${space(id)}/providers/${enc(provider)}/key`, input),
  removeProviderKey: (id: string, provider: string) =>
    request<boolean>('DELETE', `${space(id)}/providers/${enc(provider)}/key`),
  listProviders: () => request<ProviderView[]>('GET', '/api/providers'),
  saveProvider: (input: ProviderInput) => request<ProviderView>('PUT', '/api/providers', input),
  deleteProvider: (id: string) => request<DeleteResponse>('DELETE', `/api/providers/${enc(id)}`),
  listModels: () => request<ModelOption[]>('GET', '/api/models'),
  saveModel: (input: ModelInput) => request<ModelOption>('PUT', '/api/models', input),
  deleteModel: (id: string) => request<DeleteResponse>('DELETE', `/api/models/${enc(id)}`),
  getGlobalInstructions: () => request<Instructions>('GET', '/api/settings/instructions'),
  setGlobalInstructions: (instructions: string) =>
    request<Instructions>('PUT', '/api/settings/instructions', { instructions }),

  createChannel: (input: ChannelInput) => request<Channel>('POST', '/api/channels', input),
  updateChannel: (id: string, input: ChannelPatch) =>
    request<Channel>('PATCH', `/api/channels/${enc(id)}`, input),
  deleteChannel: (id: string) => request<DeleteResponse>('DELETE', `/api/channels/${enc(id)}`),
};
