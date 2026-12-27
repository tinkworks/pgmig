DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM p1 WHERE g <> n + 2 OR k <> n + 2) OR EXISTS (SELECT 1 FROM p2 WHERE g <> n * 2 OR k <> m * 3) THEN
        RAISE 'a partition is wrong';
    END IF;
END $$;
