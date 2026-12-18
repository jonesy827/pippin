# Homepage

The site is static. The three video files are deployed alongside the page and kept outside Git. To preview the demo from a fresh checkout, run these commands from the repository root.

```sh
cd site
for file in hero.webm hero.mp4 hero-mobile.mp4; do
  test -f "$file" || curl -fLO "https://getpippin.dev/$file" || exit 1
done
python3 -m http.server --bind 127.0.0.1 8000
```

Open [localhost:8000](http://localhost:8000). Include all three videos, `pippin.svg` and `index.html` when deploying.
