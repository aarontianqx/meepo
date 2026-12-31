-- Changes to the Channel revoke visibility of removed sources, including their history.
CREATE FUNCTION reconcile_sources() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF (OLD.space_id, OLD.app_id) IS DISTINCT FROM (NEW.space_id, NEW.app_id) THEN
            DELETE FROM im_people WHERE channel_id = OLD.id;
            DELETE FROM search_sources WHERE channel_id = OLD.id;
        ELSE
            DELETE FROM search_sources WHERE channel_id = OLD.id AND chat_id <> ''
                AND NOT (NEW.bound_chat_ids ? chat_id);
        END IF;
    END IF;
    INSERT INTO search_sources(id, channel_id, chat_id)
        SELECT gen_random_uuid()::text, NEW.id, value
        FROM jsonb_array_elements_text(NEW.bound_chat_ids || '[""]'::jsonb)
        ON CONFLICT DO NOTHING;
    RETURN NEW;
END;
$$;
CREATE TRIGGER channel_sources AFTER INSERT OR UPDATE OF app_id, space_id, bound_chat_ids
    ON channels FOR EACH ROW EXECUTE FUNCTION reconcile_sources();

CREATE FUNCTION unlink_member() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE im_people SET member = NULL, link = NULL WHERE member = OLD.user_id
        AND channel_id IN (SELECT id FROM channels WHERE space_id = OLD.space_id);
    RETURN OLD;
END;
$$;
CREATE TRIGGER unlink_member BEFORE DELETE ON space_members
    FOR EACH ROW EXECUTE FUNCTION unlink_member();

CREATE FUNCTION remove_space_accounts() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM access_grants WHERE space_id = OLD.id;
    DELETE FROM access_connections WHERE owner = 'space:' || OLD.id;
    RETURN OLD;
END;
$$;
CREATE TRIGGER remove_space_accounts BEFORE DELETE ON spaces
    FOR EACH ROW EXECUTE FUNCTION remove_space_accounts();

CREATE FUNCTION touch_session() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- A later revision must never commit first or incremental readers can miss changes.
    PERFORM 1 FROM spaces WHERE id = NEW.space_id FOR NO KEY UPDATE;
    NEW.revision := nextval('session_revision');
    IF TG_OP = 'UPDATE' AND NEW.closed_at IS NOT NULL AND OLD.closed_at IS NULL THEN
        DELETE FROM visible_messages WHERE session_id = NEW.id;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER touch_session BEFORE INSERT OR UPDATE OF last_active_at, closed_at, bound_worker_id
    ON sessions FOR EACH ROW EXECUTE FUNCTION touch_session();

-- Capture the delivery obligation before the Run can be observed or recovered.
CREATE FUNCTION prepare_run() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.session_id IS NOT NULL THEN
        DELETE FROM access_pending WHERE run_id IN (SELECT id FROM runs WHERE session_id = NEW.session_id);
        IF EXISTS (SELECT FROM sessions WHERE id = NEW.session_id AND channel_id IS NOT NULL) THEN
            NEW.delivery := 'pending';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER prepare_run BEFORE INSERT ON runs FOR EACH ROW EXECUTE FUNCTION prepare_run();

-- Every entry into running takes a fresh snapshot. No token material is copied.
CREATE FUNCTION transition_run() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.session_id IS NOT NULL THEN
        UPDATE sessions SET revision = nextval('session_revision') WHERE id = NEW.session_id;
    END IF;
    IF NEW.status = 'running' THEN
        INSERT INTO run_applications(run_id, kind, channel_id, app_id)
            SELECT NEW.id, kind, id, app_id FROM channels WHERE space_id = NEW.space_id;
        INSERT INTO access_pins(run_id, provider_key, grant_id)
            SELECT NEW.id, g.provider_key, g.id FROM access_grants g
            WHERE g.space_id = NEW.space_id AND
                (g.owner = (SELECT principal FROM access_origins WHERE subject_id = NEW.id)
                 OR (g.owner = 'space:' || NEW.space_id AND NOT EXISTS (
                    SELECT FROM access_grants m JOIN access_origins o ON m.owner = o.principal
                    WHERE o.subject_id = NEW.id AND m.space_id = g.space_id AND m.provider_key = g.provider_key)))
            ON CONFLICT DO NOTHING;
    ELSIF OLD.status = 'running' THEN
        DELETE FROM search_refs WHERE run_id = NEW.id;
        DELETE FROM run_applications WHERE run_id = NEW.id;
    END IF;
    IF NEW.status NOT IN ('queued', 'dispatched', 'running') THEN
        DELETE FROM access_pins WHERE run_id = NEW.id;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER transition_run AFTER UPDATE OF status ON runs FOR EACH ROW
    WHEN (OLD.status IS DISTINCT FROM NEW.status) EXECUTE FUNCTION transition_run();

CREATE FUNCTION remember_success() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE spaces SET first_success = TRUE WHERE id = NEW.space_id AND NOT first_success;
    RETURN NEW;
END;
$$;
CREATE TRIGGER successful_session AFTER UPDATE OF status ON runs FOR EACH ROW
    WHEN (NEW.session_id IS NOT NULL AND NEW.status = 'completed') EXECUTE FUNCTION remember_success();
CREATE TRIGGER successful_ticket AFTER UPDATE OF status ON tickets FOR EACH ROW
    WHEN (NEW.status = 'completed') EXECUTE FUNCTION remember_success();
