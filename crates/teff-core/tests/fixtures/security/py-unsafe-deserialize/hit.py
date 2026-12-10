import pickle
import yaml

data = open("a", "rb").read()
obj = pickle.loads(data)
cfg = yaml.load(open("c.yml"))
