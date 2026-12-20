import { useMemo, useState } from "react";
import { IconAlertTriangle, IconX } from "@tabler/icons-react";

import { Button } from "./components/ui";
import {
  dismissAnnouncement,
  isAnnouncementDismissed,
  type PinnedAnnouncement,
} from "./pinnedAnnouncement";

export function PinnedAnnouncementBanner({
  announcement,
  launchId,
}: {
  announcement: PinnedAnnouncement | null;
  launchId?: string;
}) {
  const [closed, setClosed] = useState<{ id: string; launchId?: string } | null>(null);
  const id = announcement?.id;
  const storedDismissed = useMemo(
    () => Boolean(id && launchId && isAnnouncementDismissed(id, launchId)),
    [id, launchId],
  );
  if (
    !announcement ||
    storedDismissed ||
    (closed?.id === announcement.id && closed.launchId === launchId)
  ) {
    return null;
  }

  const handleClose = () => {
    if (launchId) dismissAnnouncement(announcement.id, launchId);
    setClosed({ id: announcement.id, launchId });
  };

  return (
    <div className="pinned-announcement" role="status">
      <IconAlertTriangle size={15} className="pinned-announcement-icon" aria-hidden="true" />
      <p className="pinned-announcement-copy">
        <strong>{announcement.title}</strong>
        <span>{announcement.text}</span>
      </p>
      <Button
        aria-label="关闭公告，本次启动内不再提示"
        className="pinned-announcement-close"
        onClick={handleClose}
        size="icon-sm"
        variant="ghost"
      >
        <IconX size={14} aria-hidden="true" />
      </Button>
    </div>
  );
}
