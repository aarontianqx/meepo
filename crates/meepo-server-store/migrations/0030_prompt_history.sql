-- Both unassigned history and the entries assigned to one input are read in sequence order.
DROP INDEX session_events_undelivered;
CREATE INDEX session_events_history ON session_events(session_id, delivered_run_id, seq)
  WHERE history_only = 1;
