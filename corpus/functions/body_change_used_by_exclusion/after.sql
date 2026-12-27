DO $$
DECLARE q text; by_index text; by_table text;
BEGIN
    FOREACH q IN ARRAY ARRAY[
        'SELECT n FROM t WHERE f(n) = 12 AND n > 0'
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
