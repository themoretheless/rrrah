(require '[de.nihas101.phash.core :as c] '[de.nihas101.phash.utils :as u]
 '[de.nihas101.phash.a-hash :as a] '[de.nihas101.phash.d-hash :as d]
 '[de.nihas101.phash.p-hash :as p] '[de.nihas101.phash.w-hash :as w]
 '[de.nihas101.phash.dct :as dct] '[clojure.string :as s])
(let [folder (java.io.File. "test/de/nihas101/phash/test_images")
 files (sort-by #(.getPath %) (filter #(.isFile %) (file-seq folder)))
 algorithms [["ahash" (a/a-hash)] ["dhash" (d/d-hash)] ["phash" (p/p-hash)] ["whash" (w/w-hash)]]]
 (with-open [out (clojure.java.io/writer (first *command-line-args*))]
  (.write out "algorithm,family,variant,hash\n")
  (doseq [file files :let [img (u/load-image (.getPath file))
    family (s/replace (.getName file) #"\.[^.]+$" "") variant (.getName (.getParentFile file))]
    [name algo] algorithms]
   (.write out (str name "," family "," variant "," (c/perceptual-hash algo img) "\n")))))
(let [input (vec (for [y (range 32) x (range 32)] (+ (* 3 x) (* 5 y) (mod (* x y) 7))))
 output (dct/discrete-cosine-transform-32x32 input)]
 (spit (second *command-line-args*) (str "{\"input\":[" (s/join "," input) "],\"output\":[" (s/join "," output) "]}")))
(println "Exported original corpus hashes and DCT coefficients")
