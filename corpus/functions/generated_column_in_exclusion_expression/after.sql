DO $$ BEGIN IF EXISTS (SELECT 1 FROM t WHERE g <> n + 2) OR (SELECT count(*) FROM t) <> 20 THEN RAISE 't is wrong'; END IF; END $$;
