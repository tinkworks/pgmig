DO $$ BEGIN IF (SELECT count(*) FROM t WHERE g = n + 2) <> 3 OR (SELECT count(*) FROM u WHERE g = n + 2) <> 3 THEN RAISE 'old values'; END IF; END $$;
