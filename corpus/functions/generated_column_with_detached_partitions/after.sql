DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM (TABLE p UNION ALL TABLE p1 UNION ALL TABLE p3) t WHERE g <> n + 2) OR (SELECT count(*) FROM p) <> 20 THEN
        RAISE 'a table is wrong';
    END IF;
END $$;
