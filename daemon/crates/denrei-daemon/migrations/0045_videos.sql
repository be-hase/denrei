-- Videos (docs/spec/02-agent-adapters.md#videos): how long one is, in seconds, and the sheets of
-- its stills, a JSON list of ids of attachments of the kind `sheet`, in order.
ALTER TABLE attachments ADD COLUMN seconds INTEGER;
ALTER TABLE attachments ADD COLUMN sheets TEXT NOT NULL DEFAULT '[]';
