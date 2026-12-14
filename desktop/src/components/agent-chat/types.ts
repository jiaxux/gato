import type {
  ChatMessage,
  ChatPeerSummary,
  PlanSummary,
  SendChatPayload,
} from "../../lib/ipc";
import type { AgentChatDrawerProps } from "../../lib/uiTypes";

export interface AgentChatUnreadSummary {
  totalUnread: number;
  activePeers: number;
}

export interface AgentChatDrawerSlackProps extends AgentChatDrawerProps {
  /**
   * When true, renders natively inside the workspace flex shell with a solid
   * opaque surface and hairline divider (no `fixed inset-0` blocking modal scrim).
   */
  docked?: boolean;
  /**
   * Persisted human read cursors keyed by channel key (`"all"`, `"dm:<peerId>"`,
   * `"group:<name>"`). Falls back to internal state when omitted.
   */
  readSeqByChannel?: Record<string, number>;
  /**
   * Called whenever the user views a channel containing newer messages so the
   * workspace store can persist the human read watermark.
   */
  onMarkChannelRead?: (channelKey: string, seq: number) => void;
  /**
   * Reports live profile-wide unread and active peer totals for the MainStage
   * top-right Peers button.
   */
  onUnreadSummaryChange?: (summary: AgentChatUnreadSummary) => void;
  /**
   * Optional shortcut to open the agent-to-agent handoff (`AskAgentModal`) flow.
   */
  onOpenAskAgent?: () => void;
}

export type ChannelSelection =
  | { kind: "all" }
  | { kind: "dm"; peerId: string }
  | { kind: "group"; groupName: string };

export interface EnrichedPeer extends ChatPeerSummary {
  branch: string | null;
  planSummary: PlanSummary | null;
  swarmActive: boolean;
  chatActive: boolean;
  artifactDir?: string;
  isLiveSession: boolean;
}

export interface OptimisticChatMessage extends ChatMessage {
  clientId: string;
  optimisticStatus: "sending" | "failed";
  errorMessage?: string;
  retryPayload: SendChatPayload;
}

export type DisplayChatMessage = ChatMessage & {
  clientId?: string;
  optimisticStatus?: "sending" | "failed";
  errorMessage?: string;
  retryPayload?: SendChatPayload;
};

export interface ReplyContext {
  seq: number;
  fromId: string;
  fromTitle: string;
  preview: string;
}

export interface ComposerFeedback {
  tone: "success" | "error";
  text: string;
}

export type ThreadCardState = "idle" | "active" | "dimmed";

export interface MentionCandidate {
  id: string;
  handle: string;
  label: string;
  kind: "peer" | "all" | "group";
  peerId?: string;
  tool?: string;
  status?: string;
  subtitle?: string;
}

export type ComposerRoute =
  | {
      mode: "reply";
      targetId: string;
      targetTitle: string;
      replyTo: number;
    }
  | {
      mode: "direct";
      targets: Array<{ id: string; title: string; tool?: string }>;
      kind: "ask" | "message";
      autoRoutedFromMention: boolean;
    }
  | {
      mode: "broadcast";
      groupName?: string;
      label: string;
    };

export type TimelineFeedEntry =
  | {
      kind: "date-divider";
      key: string;
      label: string;
    }
  | {
      kind: "message";
      key: string;
      msg: DisplayChatMessage;
      isGroupStart: boolean;
    };

export interface GroupChannelSummary {
  name: string;
  memberCount: number;
}
