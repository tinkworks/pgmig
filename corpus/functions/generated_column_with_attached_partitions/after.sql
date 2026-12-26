DO $$ BEGIN IF EXISTS (SELECT 1 FROM p WHERE g <> n + 2) OR (SELECT count(*) FROM p) <> 100 THEN RAISE 'p is wrong'; END IF; END $$;
