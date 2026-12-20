import type { ChatMessage, ChatPeerSummary, SendChatMessageRequest } from "../../lib/api";
import type { PlanSummary } from "../../lib/types";

export type ChannelSelection = { kind: "all" } | { kind: "dm"; peerId: string } | { kind: "group"; groupName: string };

export interface EnrichedPeer extends ChatPeerSummary {
  branch: string | null;
  planSummary: PlanSummary | null;
  chatActive: boolean;
  isLiveSession: boolean;
}

export interface OptimisticChatMessage extends ChatMessage {
  clientId: string;
  optimisticStatus: "sending" | "failed";
  errorMessage?: string;
  retryPayload: SendChatMessageRequest;
}

export type DisplayChatMessage = ChatMessage & {
  clientId?: string;
  optimisticStatus?: "sending" | "failed";
  errorMessage?: string;
  retryPayload?: SendChatMessageRequest;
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

export type ChatBodyToken =
  | { kind: "text"; value: string }
  | { kind: "code"; value: string }
  | { kind: "command"; value: string }
  | { kind: "path"; value: string }
  | { kind: "mention"; value: string }
  | { kind: "ref"; value: string; seq: number };

export interface ThreadIndex {
  rootBySeq: Map<number, number>;
  membersByRoot: Map<number, Set<number>>;
}

export interface ChannelUnreadComputation {
  unreadByChannel: Record<string, number>;
  maxSeqByChannel: Record<string, number>;
  totalUnread: number;
  latestSnippetByPeer: Map<string, string>;
  latestTsByPeer: Map<string, string>;
  latestSeqByPeer: Map<string, number>;
  latestMessageByChannel: Map<string, ChatMessage>;
}
