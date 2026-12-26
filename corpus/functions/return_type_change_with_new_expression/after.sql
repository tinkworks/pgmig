DO $$ BEGIN
    IF (SELECT ARRAY[same, edited] FROM public.t) <> '{6,15}' THEN
        RAISE EXCEPTION 'the values are not those of the new expressions';
    END IF;
END $$;
