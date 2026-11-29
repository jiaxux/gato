/**
 * Clean barrel exporting all 7 Gato Desktop Liquid Glass modals & drawers,
 * plus the composite `<Modals {...props} />` renderer matching `uiTypes.ts`.
 */

import type { ModalProps } from "../lib/uiTypes";
import { AgentChatDrawer } from "./modals/AgentChatDrawer";
import { AskAgentModal } from "./modals/AskAgentModal";
import { CommandPalette } from "./modals/CommandPalette";
import { NewSessionModal } from "./modals/NewSessionModal";
import { QuickFileOpenModal } from "./modals/QuickFileOpenModal";
import { RenameSessionModal } from "./modals/RenameSessionModal";
import { SessionContextModal } from "./modals/SessionContextModal";

export {
  AgentChatDrawer,
  AskAgentModal,
  CommandPalette,
  NewSessionModal,
  QuickFileOpenModal,
  RenameSessionModal,
  SessionContextModal,
};

export function Modals({
  newSession,
  commandPalette,
  quickFileOpen,
  askAgent,
  agentChatDrawer,
  renameSession,
  sessionContext,
}: ModalProps) {
  return (
    <>
      <NewSessionModal {...newSession} />
      <CommandPalette {...commandPalette} />
      <QuickFileOpenModal {...quickFileOpen} />
      <AskAgentModal {...askAgent} />
      <AgentChatDrawer {...agentChatDrawer} />
      <RenameSessionModal {...renameSession} />
      <SessionContextModal {...sessionContext} />
    </>
  );
}
