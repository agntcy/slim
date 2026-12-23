-- Highest link epoch the control plane accepted for the link: the epoch the
-- source node set on the link negotiation of the connection whose report
-- claimed the link. A report with an older epoch does not move the link.
-- 0 = unknown (claimed by a node that does not send epochs).
ALTER TABLE links ADD COLUMN link_epoch BIGINT NOT NULL DEFAULT 0;
