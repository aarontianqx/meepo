-- Poll only delivered confirmation controls, independent of total chat history.
CREATE INDEX pending_share_cards ON run_cards(channel_id, updated_at)
WHERE settled=1 AND json_extract(state,'$.offerShare')=1
  AND json_type(state,'$.shareRetry.nextAt') IS NOT 'null';
