CREATE INDEX user_turn_origin ON session_events(run_id) WHERE type='user_message';
