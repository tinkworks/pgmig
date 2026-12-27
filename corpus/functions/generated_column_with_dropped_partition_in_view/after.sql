DO $$ BEGIN IF EXISTS (SELECT 1 FROM p WHERE g <> n + 2) OR (SELECT count(*) FROM p) <> 20 THEN RAISE 'p is wrong'; END IF; END $$;
DO $$ BEGIN IF EXISTS (SELECT 1 FROM v WHERE g <> n + 2) THEN RAISE 'v has old values'; END IF; END $$;
