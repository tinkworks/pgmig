DO $$ BEGIN IF EXISTS (SELECT 1 FROM p WHERE g <> n + 2) THEN RAISE 'a generated column has values of the old function'; END IF; END $$;
DO $$
DECLARE q text; by_index text; by_table text;
BEGIN
    FOREACH q IN ARRAY ARRAY[
        'SELECT n FROM p WHERE f(n) = 12',
        'SELECT n FROM p2 WHERE f(id) = 14'
    ] LOOP
        PERFORM set_config('enable_seqscan', 'off', true);
        EXECUTE q INTO by_index;
        PERFORM set_config('enable_seqscan', 'on', true);
        PERFORM set_config('enable_indexscan', 'off', true);
        PERFORM set_config('enable_bitmapscan', 'off', true);
        EXECUTE q INTO by_table;
        PERFORM set_config('enable_indexscan', 'on', true);
        PERFORM set_config('enable_bitmapscan', 'on', true);
        IF by_index IS NULL OR by_index IS DISTINCT FROM by_table THEN
            RAISE '%: % by index, % by table', q, by_index, by_table;
        END IF;
    END LOOP;
END $$;
