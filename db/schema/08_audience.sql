CREATE TABLE space_suspensions (
    space_id TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    principal TEXT NOT NULL,
    PRIMARY KEY (space_id,principal)
);

-- A retired application or an unresolved sender never turns a DM into shared work.
CREATE FUNCTION window_audience(w windows) RETURNS text LANGUAGE sql STABLE AS $$
    SELECT CASE
      WHEN w.private_owner IS NOT NULL THEN 'private'
      WHEN w.automation THEN 'automation'
      WHEN w.channel_id IS NULL OR w.thread_id='_group'
         OR EXISTS(SELECT FROM sessions s WHERE s.window_id=w.id AND s.kind='thread') THEN 'shared'
      ELSE 'private' END
$$;

CREATE FUNCTION window_visible(address text, viewer text) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS(
      SELECT FROM windows w JOIN space_members m ON m.space_id=w.space_id
      WHERE w.id=address AND m.user_id=viewer AND CASE window_audience(w)
        WHEN 'shared' THEN TRUE
        WHEN 'automation' THEN m.role IN ('owner','operator')
        ELSE w.private_owner=viewer OR EXISTS(
            SELECT FROM external_identities i JOIN channels c ON c.id=w.channel_id
            WHERE c.app_id=w.app_id AND c.space_id=w.space_id
              AND i.issuer='im/'||c.kind||'/'||w.app_id AND i.subject=w.thread_id
              AND i.principal=viewer AND NOT i.disabled)
      END)
$$;

CREATE FUNCTION sender_blocked(channel text, sender text) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS(SELECT FROM channels c JOIN external_identities i
        ON i.issuer='im/'||c.kind||'/'||c.app_id AND i.subject=sender
        WHERE c.id=channel AND (i.disabled OR EXISTS(
            SELECT FROM space_suspensions b WHERE b.space_id=c.space_id AND b.principal=i.principal)))
$$;

-- Apply the same audience to single-rule management and to lists, before
-- loading any private instructions or destinations.
CREATE FUNCTION schedule_visible(sc schedules, viewer text) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS(SELECT FROM space_members m WHERE m.space_id=sc.space_id
                    AND m.user_id=viewer AND m.role IN ('operator','owner'))
        AND (sc.team OR NOT EXISTS(SELECT FROM access_origins o
             WHERE o.subject_id=sc.id AND o.principal<>viewer))
        AND (sc.window_id IS NULL OR window_visible(sc.window_id,viewer))
        AND (sc.report_to IS NULL OR window_visible(sc.report_to,viewer))
        AND NOT EXISTS(SELECT FROM sessions s
            WHERE s.id IN (sc.owner_session_id,sc.session_id,sc.action->>'originSessionId')
              AND NOT window_visible(s.window_id,viewer))
$$;
