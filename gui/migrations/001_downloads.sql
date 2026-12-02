-- A bucket object's downloaded copy, in the cache folder: whether there is one is
-- recorded here (it used to be worked out by looking through the folder), so a
-- download or a copy removed for room is one row changed, and the lists hear of it
-- as of any other change to a track.
--
-- `cached_size`: the copy's size in bytes; NULL: not downloaded. `cached_used`: when
-- it was last used (unix seconds): the copies used least recently go first when the
-- cache is over its limit. Both NULL for a file on this computer.
--
-- The folder is still what's true (a cleaner may empty it): the two are made to
-- agree when the app starts and after a bucket is read through (bucket::reconcile).
ALTER TABLE files ADD COLUMN cached_size INTEGER;
ALTER TABLE files ADD COLUMN cached_used INTEGER;
