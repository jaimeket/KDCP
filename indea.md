# KDCP

KDCP or Ketcom DCP is a software made in Rust to make DCPs of films for free, open source, fast and reliable thanks to Rust.

The app will have three parts:

1. Editor: it simulates the DCP-o-matic 2 system, here we ingest the film, we set up the folder to work, the output, input, etc. 
2. Player: here we can play the DCPs we create, or DCPs we recieve.
3. Batch conversor: from the Editor we can send it to the Batch converter where we can export it in bulk.
4. KDM creator: to create KDM such as DCP-o-matic

## Tools

It is based, as we said before in (DCP-o-matic)[https://git.carlh.net/git/dcpomatic.git] which the Git source is in the link. I love how the Artcraft designed in Rust their UX/UI and we should copy their look and feel, the Git for it's film editor is (here)[https://github.com/storytold/filmcraft]. I believe the systems work with FFMpeg, but advise if not.

In the future, we should look into converting FFMpeg into Rust, but since it works now it shouldn't worry us.

## Plan

1. Define architecture and concrete plan.
2. Create the underlying backend/engine for the whole system to work.
3. Start with the editor following the same system as DCP-o-matic, same fields, etc. the only thing to make better is the fitting of the image, which should be proportional using percentages and keeping aspect ratio to fill the screen.
4. Continue with the Player.
5. Since we created the engine already (maybe create a 'render engine' app that all apps are connected to).
6. KDM creator.