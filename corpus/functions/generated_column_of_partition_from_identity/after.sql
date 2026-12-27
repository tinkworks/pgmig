DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM p1 WHERE g <> id + 2) OR EXISTS (SELECT 1 FROM p21 WHERE g <> (id + 2) * 2)
        OR EXISTS (SELECT 1 FROM q1 WHERE g <> id + 2) OR EXISTS (SELECT 1 FROM r1 WHERE g <> id + 2) THEN
        RAISE 'a partition is wrong';
    END IF;
END $$;
