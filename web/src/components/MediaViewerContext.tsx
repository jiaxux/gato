import { createContext, useContext } from "react";

export interface MediaViewerContextValue {
  /** Active session ID used to resolve `/api/sessions/:id/media?path=...`. */
  sessionId?: string | null;
  /** Open the fullscreen media preview modal for `mediaPath`. */
  onOpenMedia?: (mediaPath: string, sessionId?: string) => void;
}

export const MediaViewerContext = createContext<MediaViewerContextValue>({});

export function useMediaViewer(): MediaViewerContextValue {
  return useContext(MediaViewerContext);
}
