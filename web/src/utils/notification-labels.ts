import type { NotificationKind } from "../api/client";

export const notificationLabels: Record<NotificationKind, string> = {
  mention: "Mention",
  comment_reply: "Comment reply",
  review_requested: "Review requested",
  doc_approved: "Document approved",
  agent_suggestion: "Agent suggestion",
};
