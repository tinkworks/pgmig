DO $$ BEGIN IF EXISTS (SELECT 1 FROM t WHERE g <> n + 3) THEN RAISE 't is wrong'; END IF; END $$;
