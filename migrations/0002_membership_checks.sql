-- New members start outside the group until Telegram confirms them, and a
-- confirmation only stands in for a failed check while it's recent (DESIGN.md
-- §3). Members Telegram was never asked about are asked about the next time
-- they show up, like everyone else.
ALTER TABLE member ADD COLUMN check_failed_at TEXT;
UPDATE member SET in_group = 0 WHERE kind = 'human' AND checked_at IS NULL;
