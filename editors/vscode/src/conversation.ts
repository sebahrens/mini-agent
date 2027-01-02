import type * as acp from '@agentclientprotocol/sdk';

export class SessionUnavailableError extends Error {
  constructor(message = 'The ACP session is no longer available') {
    super(message);
    this.name = 'SessionUnavailableError';
  }
}

export interface ConversationSession {
  prompt(
    content: string | readonly acp.ContentBlock[],
    onUpdate: (update: acp.SessionUpdate) => void,
    signal: AbortSignal,
  ): Promise<acp.StopReason>;
  close(): Promise<void>;
  /** Permission modes the agent advertised, with the current one. */
  modes?(): acp.SessionModeState | undefined;
  setMode?(modeId: string): Promise<void>;
  /** Slash commands the agent advertised for this session. */
  commands?(): readonly acp.AvailableCommand[];
  /** Commands the agent advertised beyond what the session keeps. */
  droppedCommands?(): number;
  configOptions?(): readonly acp.SessionConfigOption[];
  setConfigOption?(configId: string, value: string): Promise<void>;
}

export type ConversationSessionFactory = () => Promise<ConversationSession>;

/** Runs lifecycle transitions in call order and keeps the queue usable after failures. */
export class SerialTransitionQueue {
  private tail: Promise<void> = Promise.resolve();

  run(operation: () => Promise<void>): Promise<void> {
    const result = this.tail.then(operation);
    this.tail = result.catch(() => undefined);
    return result;
  }
}

/** Keeps one ACP session across chat turns and recreates it once if the agent closed it. */
export class Conversation {
  private session: ConversationSession | undefined;
  private creating: Promise<ConversationSession> | undefined;
  private prompting = false;

  constructor(private readonly createSession: ConversationSessionFactory) {}

  async prompt(
    text: string | readonly acp.ContentBlock[],
    onUpdate: (update: acp.SessionUpdate) => void,
    signal: AbortSignal,
  ): Promise<acp.StopReason> {
    if (signal.aborted) { return 'cancelled'; }
    if (this.prompting) { throw new Error('Mini Agent is already handling a prompt in this workspace.'); }

    this.prompting = true;
    try {
      for (let attempt = 0; attempt < 2; attempt += 1) {
        const session = await this.ensureSession();
        if (signal.aborted) { return 'cancelled'; }
        try {
          return await session.prompt(text, onUpdate, signal);
        } catch (error) {
          if (!(error instanceof SessionUnavailableError) || attempt > 0 || signal.aborted) {
            throw error;
          }
          await this.discardSession(session);
        }
      }
      throw new Error('Mini Agent could not recreate its ACP session.');
    } finally {
      this.prompting = false;
    }
  }

  get isPrompting(): boolean { return this.prompting; }

  /** The attached session, created on demand while no prompt is running. */
  async current(): Promise<ConversationSession> {
    if (this.prompting) { throw new Error('Wait for the current prompt to settle.'); }
    return this.ensureSession();
  }

  async adopt(session: ConversationSession): Promise<void> {
    if (this.prompting) { throw new Error('Wait for the current ACP prompt to settle before resuming a saved session.'); }
    this.prompting = true;
    try {
      await this.close();
      this.session = session;
    } finally { this.prompting = false; }
  }

  async close(): Promise<void> {
    const session = this.session;
    const creating = this.creating;
    this.invalidate();
    if (session) { await session.close(); }
    if (creating) { await creating.catch(() => undefined); }
  }

  /** Drops routing state after a process exit; no protocol close is possible then. */
  invalidate(): void {
    this.session = undefined;
    this.creating = undefined;
  }

  private async ensureSession(): Promise<ConversationSession> {
    if (this.session) { return this.session; }
    if (this.creating) { return this.creating; }
    const creating = this.createSession().then(async session => {
      if (this.creating !== creating) {
        await session.close();
        throw new SessionUnavailableError();
      }
      this.session = session;
      return session;
    }).finally(() => {
      if (this.creating === creating) { this.creating = undefined; }
    });
    this.creating = creating;
    return creating;
  }

  private async discardSession(session: ConversationSession): Promise<void> {
    if (this.session === session) { this.session = undefined; }
    try {
      await session.close();
    } catch {
      // The agent already declared this session unavailable.
    }
  }
}
