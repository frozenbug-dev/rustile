export type Site = {
  id: string
  name: string
  place: string
  center: [number, number]
  zoom: number
  bearing: number
  pitch?: number
  europe?: boolean
}
export const sites: Site[] = [
  {
    id: 'basarab',
    name: 'Pasajul Basarab',
    place: 'Bucharest, Romania',
    center: [26.06914, 44.45043],
    zoom: 18.25,
    bearing: 13,
    pitch: 68,
  },
  {
    id: 'victoria',
    name: 'Pasajul Victoria',
    place: 'Bucharest, Romania',
    center: [26.08382, 44.45212],
    zoom: 19.4,
    bearing: 79,
    pitch: 68,
  },
  {
    id: 'unirii',
    name: 'Pasajul Unirii',
    place: 'Bucharest, Romania',
    center: [26.10372, 44.42979],
    zoom: 19.3,
    bearing: 168,
    pitch: 65,
  },
  {
    id: 'oradea',
    name: 'Underpasses',
    place: 'Oradea, Romania',
    center: [21.9394, 47.05379],
    zoom: 19.3,
    bearing: 175,
    pitch: 64,
  },
  {
    id: 'river',
    name: 'Dâmbovița crossing',
    place: 'Bucharest, Romania',
    center: [26.0606, 44.4431],
    zoom: 17.75,
    bearing: -28,
  },
  {
    id: 'footbridge',
    name: 'Riverside footbridge',
    place: 'Oradea, Romania',
    center: [21.9334, 47.05503],
    zoom: 18.8,
    bearing: 40,
  },
  {
    id: 'tram',
    name: 'Tram underpass',
    place: 'Bucharest, Romania',
    center: [26.03392, 44.4302],
    zoom: 19.2,
    bearing: 9,
    pitch: 64,
  },
  {
    id: 'rail',
    name: 'Rail bridge',
    place: 'Oradea, Romania',
    center: [21.9576, 47.0511],
    zoom: 18.5,
    bearing: 63,
    pitch: 66,
  },
  {
    id: 'frankfurt',
    name: 'Frankfurter Kreuz',
    place: 'Frankfurt, Germany',
    center: [8.604, 50.05285],
    zoom: 17.2,
    bearing: 26,
    europe: true,
  },
  {
    id: 'slussen',
    name: 'Slussen',
    place: 'Stockholm, Sweden',
    center: [18.0715, 59.32],
    zoom: 17.65,
    bearing: 31,
    europe: true,
  },
]
