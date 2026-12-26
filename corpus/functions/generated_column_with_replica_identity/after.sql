DO $$ BEGIN IF EXISTS (SELECT 1 FROM by_index WHERE g <> n + 2)
    OR EXISTS (SELECT 1 FROM by_index_with_key WHERE g <> n + 2)
    OR EXISTS (SELECT 1 FROM by_key WHERE g <> n + 2)
    OR EXISTS (SELECT 1 FROM by_nothing WHERE g <> n + 2)
    OR EXISTS (SELECT 1 FROM p WHERE g <> n + 2)
    OR EXISTS (SELECT 1 FROM q WHERE g <> n + 2) THEN RAISE 'old values'; END IF; END $$;
