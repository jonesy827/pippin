# Homepage

The site is static. The three video files are deployed alongside the page and kept outside Git. To preview the demo from a fresh checkout, run these commands from the repository root.

```sh
cd site
for file in hero.webm hero.mp4 hero-mobile.mp4; do
  test -f "$file" || curl -fLO "https://getpippin.dev/$file" || exit 1
done
python3 -m http.server --bind 127.0.0.1 8000
```

Open [localhost:8000](http://localhost:8000). Deploy all three videos with `pippin.svg`, `index.html`, `robots.txt`, `sitemap.xml` and `vercel.json`. The redirects send visitors to https://getpippin.dev/ from www and /index.html. If you add another public page, include its canonical URL in the sitemap.

Each loop starts with the launch command, then shows the four connection steps and the 16:9 desktop recording. The connection sequence is shortened to 1.8 seconds. The desktop plays at normal speed. The desktop files are 2560×1440 at 60 fps. The mobile MP4 is 1280×720 at 30 fps.

The Firefox tab shows [Spinning Earth with clouds, atmosphere, and night lights](https://svs.gsfc.nasa.gov/5570/) from NASA’s Scientific Visualization Studio. Visualization by Kel Elkins (USRA), science by William Putman (NASA/GSFC). Blue Marble data courtesy of Reto Stockli (NASA/GSFC).
