-- Claude Code conversations that a device resumed, and that denrei for Mac 0.2.0 or 0.2.1 never read:
-- the daemon stopped before it did, and followed them from their end afterwards. Their log is whole
-- and has nothing said, or starts within a reply. The largest offset has them read from their start.
UPDATE sessions SET transcript_offset = 9223372036854775807, transcript_file = NULL
WHERE agent = 'claude'
  AND id IN (SELECT session_id FROM launches WHERE agent = 'claude' AND resume IS NOT NULL
             AND session_id IS NOT NULL)
  AND (SELECT MIN(seq) FROM events WHERE session_id = sessions.id) = 1
  AND NOT EXISTS (SELECT 1 FROM events WHERE session_id = sessions.id AND kind = 'notice'
                  AND body_json LIKE '%"session.caught_up"%')
  AND COALESCE((SELECT kind FROM events WHERE session_id = sessions.id
                AND kind IN ('message.user', 'message.assistant') ORDER BY seq LIMIT 1), '')
      <> 'message.user';
