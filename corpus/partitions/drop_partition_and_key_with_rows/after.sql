DO $$ BEGIN IF (SELECT count(*) FROM o) <> 1 THEN RAISE 'the row of o is gone'; END IF; END $$;
